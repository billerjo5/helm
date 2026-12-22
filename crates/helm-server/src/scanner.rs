use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use anyhow::{ensure, Context, Result};
use chrono::Utc;
use futures_util::{stream, StreamExt};
use helm_core::{
    FileStatus, HealthStatus, Library, LiveEvent, MediaFile, ScanResult,
};
use helm_db::{Database, UpsertScannedFile};
use helm_media::probe_file;
use helm_worker::intake::SourceStamp;
use helm_worker::WorkerManager;
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::{broadcast, mpsc, Mutex, Notify, RwLock};
use tracing::{info, warn};
use walkdir::WalkDir;

const INTAKE_CHECK_TIMEOUT: Duration = Duration::from_secs(30);

static NEXT_SCAN_TOKEN_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
pub struct ScanCancelHandle {
    id: u64,
    cancelled: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl Default for ScanCancelHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl ScanCancelHandle {
    pub fn new() -> Self {
        Self {
            id: NEXT_SCAN_TOKEN_ID.fetch_add(1, Ordering::Relaxed),
            cancelled: Arc::new(AtomicBool::new(false)),
            notify: Arc::new(Notify::new()),
        }
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub async fn cancelled(&self) {
        if self.is_cancelled() {
            return;
        }
        let notified = self.notify.notified();
        if self.is_cancelled() {
            return;
        }
        notified.await;
    }
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryScanOutcome {
    #[serde(flatten)]
    pub result: ScanResult,
    pub cancelled: bool,
    pub skipped_protected: usize,
}

pub(crate) async fn collect_excluded_dirs(
    all_libraries: &[Library],
    current_lib: &Library,
) -> Vec<PathBuf> {
    // Cache and quarantine paths are global. Only exclude this library's output, since
    // downstream libraries can explicitly use another library's output as their input.
    let dirs: HashSet<PathBuf> = all_libraries
        .iter()
        .flat_map(|lib| [Some(lib.cache_dir.as_str()), lib.quarantine_dir.as_deref()])
        .chain([current_lib.output_dir.as_deref()])
        .flatten()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .collect();

    // Always keep the configured paths. Resolve aliases best-effort, without allowing an
    // unreachable mount to block the async runtime or every other library's filter setup.
    let mut out = Vec::with_capacity(dirs.len() * 2);
    let mut resolving = stream::iter(dirs)
        .map(|path| async move {
            let resolved = tokio::time::timeout(
                Duration::from_secs(2),
                tokio::fs::canonicalize(&path),
            ).await;
            (path, resolved)
        })
        .buffer_unordered(8);
    while let Some((path, resolved)) = resolving.next().await {
        if let Ok(Ok(canon)) = resolved {
            out.push(canon);
        }
        out.push(path);
    }
    out
}

pub(crate) fn is_under_any_dir(path: &Path, dirs: &[PathBuf]) -> bool {
    if dirs.iter().any(|d| path == d || path.starts_with(d)) {
        return true;
    }
    if let Ok(canon) = std::fs::canonicalize(path) {
        if dirs.iter().any(|d| canon == *d || canon.starts_with(d)) {
            return true;
        }
    }
    false
}

struct ScanFilter {
    excluded_dirs: Vec<PathBuf>,
    exts: HashSet<String>,
    excludes: Vec<String>,
}

impl ScanFilter {
    async fn new(libraries: &[Library], lib: &Library) -> Self {
        let exts: HashSet<String> = lib
            .container_filter
            .iter()
            .map(|e| e.trim().trim_start_matches('.').to_lowercase())
            .filter(|e| !e.is_empty())
            .collect();
        let excludes: Vec<String> = lib
            .exclude_patterns
            .iter()
            .map(|p| p.trim().to_lowercase())
            .filter(|p| !p.is_empty())
            .collect();
        Self {
            excluded_dirs: collect_excluded_dirs(libraries, lib).await,
            exts,
            excludes,
        }
    }

    fn includes(&self, path: &Path) -> bool {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();
        let ext = path
            .extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();
        let full = path.to_string_lossy().to_lowercase();
        !name.starts_with('.')
            && !name.ends_with(".helm.tmp")
            && (self.exts.is_empty() || self.exts.contains(&ext))
            && !self.excludes.iter().any(|pat| full.contains(pat))
            && !self.excluded_dirs.iter().any(|dir| path.starts_with(dir))
    }

    // A delayed check has no directory walk to enforce the current roots or reject symlinks.
    async fn validate_indexed(&self, lib: &Library, path: &Path, relative: &str) -> Result<()> {
        let root = lib
            .source_paths
            .iter()
            .map(Path::new)
            .find(|root| {
                path.strip_prefix(root)
                    .is_ok_and(|p| p == Path::new(relative))
            })
            .context("File is outside the configured source paths")?;
        let expected = tokio::fs::canonicalize(root).await?.join(relative);
        ensure!(
            tokio::fs::canonicalize(path).await? == expected
                && self.includes(path)
                && !self.excluded_dirs.iter().any(|dir| expected.starts_with(dir)),
            "Source is excluded or reached through a symlink"
        );
        Ok(())
    }
}

/// Resolve an unindexed source with the same exclusions as intake, without adding a row.
pub(crate) async fn probe_source_path(
    libraries: &[Library], lib: &Library, root: usize, relative: &str,
) -> Result<PathBuf> {
    ensure!(!relative.is_empty() && Path::new(relative).components()
        .all(|c| matches!(c, std::path::Component::Normal(_))), "Enter a relative file path within the selected folder");
    let base = lib.source_paths.get(root).context("Unknown library source folder")?;
    let path = Path::new(base).join(relative);
    let filter = ScanFilter::new(libraries, lib).await;
    filter.validate_indexed(lib, &path, relative).await?;
    ensure!(tokio::fs::symlink_metadata(&path).await?.is_file(), "Expected a regular media file");
    Ok(tokio::fs::canonicalize(base).await?.join(relative))
}

enum ScanMode<'a> {
    Rebuild,
    Library {
        fresh: bool,
    },
    Due(&'a MediaFile, &'a ScanFilter),
    Manual {
        expected: &'a MediaFile,
        filter: &'a ScanFilter,
        release: bool,
    },
}

// One path through the intake policy for manual, scheduled, watched and delayed scans.
// Existing rows are leased while probing. No worker lock is held over ffprobe.
// Returns `(file, inserted, probe_failed, skipped_protected)`.
async fn scan_one(
    db: &Database,
    workers: Option<&WorkerManager>,
    lib: &Library,
    path: &Path,
    relative_path: &str,
    mode: ScanMode<'_>,
) -> Result<(MediaFile, bool, bool, bool)> {
    let abs = path.to_string_lossy().to_string();
    let prior = db.get_file_by_path(&abs).await?;
    let _lease = match (workers, &prior) {
        (Some(w), Some(file)) => Some(w.acquire_file_lease(&file.id).await?),
        _ => None,
    };
    let current = match &prior {
        Some(f) => {
            let row = db
                .get_file(&f.id)
                .await?
                .context("File removed during scan")?;
            ensure!(
                row.abs_path == abs && row.library_id == lib.id && row.quarantined_path.is_none(),
                "File moved or belongs to another library"
            );
            Some(row)
        }
        None => None,
    };
    if let Some(row) = current.as_ref() {
        if matches!(mode, ScanMode::Rebuild)
            && (row.status == FileStatus::Processing || row.status == FileStatus::Staged)
        {
            return Ok((row.clone(), false, false, true));
        }
    }
    let release = matches!(mode, ScanMode::Manual { release: true, .. });
    if let ScanMode::Due(expected, filter)
    | ScanMode::Manual {
        expected, filter, ..
    } = mode
    {
        let row = current.as_ref().context("File removed")?;
        ensure!(row.id == expected.id, "File replaced");
        if release || matches!(mode, ScanMode::Due(..)) {
            ensure!(row.intake.is_some(), "File is not awaiting intake");
        }
        if release {
            ensure!(
                row.size_bytes == expected.size_bytes
                    && row.mtime_ms == expected.mtime_ms
                    && row.intake.map(|h| h.since_ms) == expected.intake.map(|h| h.since_ms),
                "Source changed while waiting to release the timer"
            );
        }
        filter.validate_indexed(lib, path, relative_path).await?;
    }
    let mut stamp = SourceStamp::read(path, lib.skip_hardlinks).await?;
    let now = Utc::now().timestamp_millis();
    let mut hold = stamp.wait(current.as_ref(), lib.intake_delay_secs, now);
    if let Some(file) = current.as_ref() {
        if stamp.matches(file) && stamp.hardlinks.is_none() {
            if release {
                hold = None;
            } else if file.intake.is_none() && matches!(mode, ScanMode::Library { fresh: false }) {
                return Ok((file.clone(), false, false, false));
            }
        }
    }

    let mut failed = false;
    let mut probe = None;
    if hold.is_none() {
        let result = probe_file(path).await;
        if lib.intake_delay_secs > 0
            || lib.skip_hardlinks
            || current.as_ref().is_some_and(|f| f.intake.is_some())
        {
            let after = SourceStamp::read(path, lib.skip_hardlinks).await?;
            if after != stamp {
                stamp = after;
                let now = Utc::now().timestamp_millis();
                hold = stamp.wait(None, lib.intake_delay_secs.max(1), now);
            }
        }
        if hold.is_none() {
            match result {
                Ok(p) => probe = Some(p),
                Err(err) if matches!(mode, ScanMode::Manual { .. }) => {
                    return Err(err).context("Could not probe media");
                }
                Err(err) => {
                    warn!(path = %path.display(), error = %err, "ffprobe failed during scan");
                    failed = true;
                }
            }
        }
    }
    let initial_status = if failed {
        FileStatus::Error
    } else if lib.transcode_profile.enabled
        || lib.flow_id.as_deref().is_some_and(|s| !s.trim().is_empty())
    {
        FileStatus::Queued
    } else {
        FileStatus::Skipped
    };
    let initial_health_status = if failed {
        HealthStatus::Error
    } else if !lib.effective_health_policy().enabled {
        HealthStatus::Unscanned
    } else {
        HealthStatus::Queued
    };
    let probed = probe.is_some();
    let probe = probe.unwrap_or_default();
    let upsert = UpsertScannedFile {
        library_id: lib.id.clone(),
        abs_path: abs,
        relative_path: relative_path.to_string(),
        file_name: path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        extension: path
            .extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase(),
        size_bytes: stamp.size,
        mtime_ms: stamp.mtime_ms,
        initial_status,
        initial_health_status,
        container: probe.container,
        video_codec: probe.video_codec,
        video_width: probe.video_width,
        video_height: probe.video_height,
        video_bit_depth: probe.video_bit_depth,
        hdr_format: probe.hdr_format,
        audio_codecs: probe.audio_codecs,
        subtitle_codecs: probe.subtitle_codecs,
        duration_secs: probe.duration_secs,
        bitrate_bps: probe.bitrate_bps,
        probe_json: probed.then_some(probe.raw_json),
    };
    let (file, inserted, skipped_protected) = if matches!(mode, ScanMode::Rebuild) {
        db.save_fresh_scan(upsert, hold, stamp.created_ms).await?
    } else {
        let (f, ins) = db.save_scan(upsert, hold, stamp.created_ms).await?;
        (f, ins, false)
    };
    Ok((file, inserted, failed, skipped_protected))
}

pub async fn scan_library(
    db: &Database,
    events: &broadcast::Sender<LiveEvent>,
    lib: &Library,
    fresh: bool,
) -> Result<ScanResult> {
    scan_library_with_workers(db, events, lib, fresh, None).await
}

pub async fn scan_library_with_workers(
    db: &Database,
    events: &broadcast::Sender<LiveEvent>,
    lib: &Library,
    fresh: bool,
    workers: Option<&WorkerManager>,
) -> Result<ScanResult> {
    let cancel = ScanCancelHandle::new();
    Ok(
        scan_library_with_cancel(db, events, lib, fresh, false, workers, &cancel)
            .await?
            .result,
    )
}

pub async fn scan_library_with_cancel(
    db: &Database,
    events: &broadcast::Sender<LiveEvent>,
    lib: &Library,
    fresh: bool,
    rebuild: bool,
    workers: Option<&WorkerManager>,
    cancel: &ScanCancelHandle,
) -> Result<LibraryScanOutcome> {
    let _ = events.send(LiveEvent::ScanStatus {
        library_id: lib.id.clone(),
        running: true,
        scanned: 0,
        added: 0,
        message: format!(
            "{} {}...",
            if fresh { "Fresh scanning" } else { "Scanning" },
            lib.name
        ),
    });

    if cancel.is_cancelled() {
        let result = ScanResult {
            library_id: lib.id.clone(),
            scanned: 0,
            added: 0,
            updated: 0,
            removed: 0,
            errors: 0,
        };
        let _ = events.send(LiveEvent::ScanStatus {
            library_id: lib.id.clone(),
            running: false,
            scanned: 0,
            added: 0,
            message: "Scan cancelled; existing index preserved".into(),
        });
        return Ok(LibraryScanOutcome {
            result,
            cancelled: true,
            skipped_protected: 0,
        });
    }

    let filter = ScanFilter::new(&db.list_libraries().await?, lib).await;
    let source_paths = lib.source_paths.clone();
    let skip_links = lib.skip_hardlinks;
    let walk_cancel = cancel.clone();

    let (discovered, healthy_roots, walk_cancelled): (
        Vec<(PathBuf, String, i64, i64, bool, Option<i64>)>,
        Vec<PathBuf>,
        bool,
    ) = tokio::task::spawn_blocking(move || {
        let mut out = Vec::new();
        let mut healthy = Vec::new();

        for root_str in &source_paths {
            if walk_cancel.is_cancelled() {
                return (out, healthy, true);
            }
            let root = PathBuf::from(root_str);
            if !root.is_dir() {
                warn!(
                    root = %root.display(),
                    "Source root is missing or not a directory; preserving existing DB records for this root"
                );
                continue;
            }
            if is_under_any_dir(&root, &filter.excluded_dirs) {
                warn!(
                    root = %root.display(),
                    "Source root overlaps an excluded cache/output directory; skipping without deleting existing DB records"
                );
                continue;
            }

            let mut had_walk_error = false;
            let walker = WalkDir::new(&root).follow_links(false).into_iter();
            let filtered = walker.filter_entry(|entry| {
                if walk_cancel.is_cancelled() {
                    return false;
                }
                // Never descend into any library's cache_dir or output_dir
                if entry.depth() > 0 && is_under_any_dir(entry.path(), &filter.excluded_dirs) {
                    return false;
                }
                true
            });

            for entry_res in filtered {
                if walk_cancel.is_cancelled() {
                    return (out, healthy, true);
                }
                let entry = match entry_res {
                    Ok(e) => e,
                    Err(err) => {
                        warn!(root = %root.display(), error = %err, "Walk error during scan; disabling deletion for this root");
                        had_walk_error = true;
                        continue;
                    }
                };

                if !entry.file_type().is_file() {
                    continue;
                }
                let path = entry.path();
                if !filter.includes(path) {
                    continue;
                }
                let Ok(meta) = entry.metadata() else {
                    had_walk_error = true;
                    continue;
                };
                let size = meta.len() as i64;
                let mtime_ms = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0);
                let rel = path
                    .strip_prefix(&root)
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_else(|_| entry.file_name().to_string_lossy().into_owned());
                #[cfg(unix)]
                let check_links = skip_links && std::os::unix::fs::MetadataExt::nlink(&meta) > 1;
                #[cfg(not(unix))]
                let check_links = skip_links;
                let created = meta.created().ok().map(|t| chrono::DateTime::<Utc>::from(t).timestamp_millis());
                out.push((path.to_path_buf(), rel, size, mtime_ms, check_links, created));
            }

            if !had_walk_error {
                healthy.push(root.clone());
                if let Ok(canon) = std::fs::canonicalize(&root) {
                    if canon != root {
                        healthy.push(canon);
                    }
                }
            }
        }
        (out, healthy, walk_cancel.is_cancelled())
    })
    .await?;

    if walk_cancelled || cancel.is_cancelled() {
        let result = ScanResult {
            library_id: lib.id.clone(),
            scanned: 0,
            added: 0,
            updated: 0,
            removed: 0,
            errors: 0,
        };
        let _ = events.send(LiveEvent::ScanStatus {
            library_id: lib.id.clone(),
            running: false,
            scanned: 0,
            added: 0,
            message: "Scan cancelled; existing index preserved".into(),
        });
        return Ok(LibraryScanOutcome {
            result,
            cancelled: true,
            skipped_protected: 0,
        });
    }

    let existing_rows = db.list_library_file_paths(&lib.id).await?;
    let existing_map: HashMap<String, _> = existing_rows
        .into_iter()
        .map(|(id, p, sz, mt, is_q, pending, created)| (p, (id, sz, mt, is_q, pending, created)))
        .collect();

    let mut seen_paths = HashSet::new();
    let mut to_probe = Vec::new();
    let mut skipped_protected = 0usize;

    let mut timestamps = Vec::new();
    for (path, rel, size, mtime_ms, check_links, created) in &discovered {
        let abs = path.to_string_lossy().to_string();
        if !seen_paths.insert(abs.clone()) {
            continue;
        }
        let needs_probe = match existing_map.get(&abs) {
            None => true,
            Some((_, _, _, true, _, _)) => {
                // Record is currently quarantined; do not overwrite its quarantine metadata.
                if fresh {
                    skipped_protected += 1;
                }
                false
            }
            Some((id, old_sz, old_mt, false, pending, previous_created)) => {
                if let Some(ms) = created {
                    if !fresh && created != previous_created && old_sz == size && old_mt == mtime_ms {
                        if let Some(path) = path.to_str() {
                            timestamps.push((id.as_str(), path, *size, *mtime_ms, *ms));
                        }
                    }
                }
                fresh || *pending || *check_links || *old_sz != *size || *old_mt != *mtime_ms
            }
        };
        if needs_probe {
            to_probe.push((path.clone(), rel.clone()));
        }
    }

    for chunk in timestamps.chunks(500) {
        if cancel.is_cancelled() {
            break;
        }
        db.update_scan_creation_times(chunk).await?;
    }

    let total_to_probe = to_probe.len();
    let mut probes = stream::iter(to_probe)
        .take_while(|_| std::future::ready(!cancel.is_cancelled()))
        .map(|(path, rel)| async move {
            if cancel.is_cancelled() {
                return None;
            }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => None,
                res = scan_one(db, workers, lib, &path, &rel, if rebuild { ScanMode::Rebuild } else { ScanMode::Library { fresh } }) => Some(res),
            }
        })
        .buffer_unordered(lib.scanner_threads as usize);
    let (mut added, mut updated, mut errors, mut probed_count) = (0usize, 0usize, 0usize, 0usize);
    while let Some(opt_result) = probes.next().await {
        let Some(result) = opt_result else {
            break;
        };
        probed_count += 1;
        match result {
            Ok((_, _, _, true)) => skipped_protected += 1,
            Ok((_, _, true, false)) => errors += 1,
            Ok((_, true, false, false)) => added += 1,
            Ok((_, false, false, false)) => updated += 1,
            Err(err) => {
                warn!(%err, "Could not refresh scanned file");
                errors += 1;
            }
        }
        if probed_count % 20 == 0 || probed_count == total_to_probe {
            let _ = events.send(LiveEvent::ScanStatus {
                library_id: lib.id.clone(),
                running: true,
                scanned: probed_count,
                added,
                message: format!(
                    "{} {}: {probed_count}/{total_to_probe} checked ({added} added)",
                    if fresh { "Fresh scanning" } else { "Scanning" },
                    lib.name
                ),
            });
        }
    }

    if cancel.is_cancelled() {
        let result = ScanResult {
            library_id: lib.id.clone(),
            scanned: probed_count,
            added,
            updated,
            removed: 0,
            errors,
        };
        info!(
            library = %lib.name,
            scanned = result.scanned,
            added = result.added,
            updated = result.updated,
            "Library scan cancelled; existing index preserved"
        );
        let _ = events.send(LiveEvent::ScanStatus {
            library_id: lib.id.clone(),
            running: false,
            scanned: result.scanned,
            added: result.added,
            message: format!(
                "Scan cancelled ({} checked, {} added); prior index preserved",
                result.scanned, result.added
            ),
        });
        return Ok(LibraryScanOutcome {
            result,
            cancelled: true,
            skipped_protected,
        });
    }

    // ONLY delete unseen DB records after a complete, uncancelled scan, and only for roots
    // that completed an error-free walk. Never prune quarantined records, files currently
    // leased/active in a worker, or rows that transitioned to processing/staged/quarantined
    // concurrently (`delete_file_if_idle`).
    let mut removed = 0usize;
    for (abs_path, (id, _, _, is_quarantined, _, _)) in &existing_map {
        if *is_quarantined {
            continue;
        }
        let path = Path::new(abs_path);
        if seen_paths.contains(abs_path) || !healthy_roots.iter().any(|r| path.starts_with(r)) {
            continue;
        }
        // A move or restore may have finished since the walk. Keep the lease through
        // the conditional delete and check the actual path again under that lease.
        let _lease = if let Some(workers) = workers {
            let Ok(lease) = workers.acquire_file_lease(id).await else {
                skipped_protected += 1;
                continue;
            };
            Some(lease)
        } else {
            None
        };
        let can_prune = if rebuild {
            // Fresh rebuild retires unseen records under healthy roots (e.g. missing or
            // newly excluded by updated container/exclude filters) without touching disk.
            true
        } else {
            matches!(tokio::fs::symlink_metadata(path).await, Err(e) if e.kind() == std::io::ErrorKind::NotFound)
        };
        if can_prune && db.delete_file_if_idle(id, abs_path).await? {
            removed += 1;
        }
    }

    let result = ScanResult {
        library_id: lib.id.clone(),
        scanned: discovered.len(),
        added,
        updated,
        removed,
        errors,
    };

    info!(
        library = %lib.name,
        fresh,
        scanned = result.scanned,
        added = result.added,
        updated = result.updated,
        removed = result.removed,
        errors = result.errors,
        skipped_protected,
        "Library scan completed"
    );

    let _ = events.send(LiveEvent::ScanStatus {
        library_id: lib.id.clone(),
        running: false,
        scanned: result.scanned,
        added: result.added,
        message: format!(
            "{} finished: {} files ({} added, {} updated, {} removed)",
            if fresh { "Fresh scan" } else { "Scan" },
            result.scanned,
            result.added,
            result.updated,
            result.removed
        ),
    });

    Ok(LibraryScanOutcome {
        result,
        cancelled: false,
        skipped_protected,
    })
}

struct WatcherGeneration {
    watchers: HashMap<String, RecommendedWatcher>,
    stopped: Arc<AtomicBool>,
}

struct ActiveScanGuard {
    active_scans: Arc<std::sync::Mutex<HashMap<String, Vec<ScanCancelHandle>>>>,
    library_id: String,
    token_id: u64,
}

impl Drop for ActiveScanGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = self.active_scans.lock() {
            if let Some(list) = map.get_mut(&self.library_id) {
                list.retain(|h| h.id != self.token_id);
                if list.is_empty() {
                    map.remove(&self.library_id);
                }
            }
        }
    }
}

pub struct FolderWatchManager {
    state: RwLock<WatcherGeneration>,
    /// Shared/exclusive barrier synchronizing all library scans (manual, periodic, automation,
    /// and folder-watcher triggered) against live database restore.
    scan_barrier: Arc<RwLock<()>>,
    scan_locks: Mutex<HashMap<String, std::sync::Weak<Mutex<()>>>>,
    active_scans: Arc<std::sync::Mutex<HashMap<String, Vec<ScanCancelHandle>>>>,
    db: Database,
    events: broadcast::Sender<LiveEvent>,
    on_scan_done: Arc<dyn Fn() + Send + Sync>,
    workers: WorkerManager,
}

impl FolderWatchManager {
    pub fn new(
        db: Database,
        events: broadcast::Sender<LiveEvent>,
        on_scan_done: Arc<dyn Fn() + Send + Sync>,
        workers: WorkerManager,
    ) -> Arc<Self> {
        Arc::new(Self {
            state: RwLock::new(WatcherGeneration {
                watchers: HashMap::new(),
                stopped: Arc::new(AtomicBool::new(false)),
            }),
            scan_barrier: Arc::new(RwLock::new(())),
            scan_locks: Mutex::new(HashMap::new()),
            active_scans: Arc::new(std::sync::Mutex::new(HashMap::new())),
            db,
            events,
            on_scan_done,
            workers,
        })
    }

    fn register_scan_handle(&self, library_id: &str) -> (ScanCancelHandle, ActiveScanGuard) {
        let handle = ScanCancelHandle::new();
        let token_id = handle.id;
        if let Ok(mut map) = self.active_scans.lock() {
            map.entry(library_id.to_string())
                .or_default()
                .push(handle.clone());
        }
        let guard = ActiveScanGuard {
            active_scans: self.active_scans.clone(),
            library_id: library_id.to_string(),
            token_id,
        };
        (handle, guard)
    }

    /// Signal cancellation for any active or queued scan on `library_id`.
    /// Returns `true` if at least one scan handle was signalled.
    pub fn cancel_scan(&self, library_id: &str) -> bool {
        let handles = self
            .active_scans
            .lock()
            .ok()
            .and_then(|map| map.get(library_id).cloned())
            .unwrap_or_default();
        if handles.is_empty() {
            return false;
        }
        for h in handles {
            h.cancel();
        }
        true
    }

    /// Signal cancellation for all currently active scans across all libraries.
    pub fn cancel_all_scans(&self) -> usize {
        let all: Vec<ScanCancelHandle> = self
            .active_scans
            .lock()
            .ok()
            .map(|map| map.values().flatten().cloned().collect())
            .unwrap_or_default();
        let count = all.len();
        for h in all {
            h.cancel();
        }
        count
    }

    /// Return the IDs of libraries currently running a scan.
    pub fn active_scan_library_ids(&self) -> Vec<String> {
        self.active_scans
            .lock()
            .ok()
            .map(|map| {
                let mut ids: Vec<String> = map.keys().cloned().collect();
                ids.sort();
                ids
            })
            .unwrap_or_default()
    }

    pub(crate) async fn upload_barrier(&self) -> tokio::sync::RwLockReadGuard<'_, ()> {
        self.scan_barrier.read().await
    }

    pub async fn library_lock(&self, id: &str) -> Arc<Mutex<()>> {
        let mut locks = self.scan_locks.lock().await;
        locks.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = locks.get(id).and_then(std::sync::Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(Mutex::new(()));
        locks.insert(id.to_string(), Arc::downgrade(&lock));
        lock
    }

    pub async fn rescan(&self, file: &MediaFile, release: bool) -> Result<MediaFile> {
        let _lock = self.library_lock(&file.library_id).await.lock_owned().await;
        let _barrier = self.scan_barrier.read().await;
        let lib = self
            .db
            .get_library(&file.library_id)
            .await?
            .context("Library removed")?;
        let filter = ScanFilter::new(&self.db.list_libraries().await?, &lib).await;
        let (updated, _, _, _) = scan_one(
            &self.db,
            Some(&self.workers),
            &lib,
            Path::new(&file.abs_path),
            &file.relative_path,
            ScanMode::Manual {
                expected: file,
                filter: &filter,
                release,
            },
        )
        .await?;
        (self.on_scan_done)();
        Ok(updated)
    }

    /// Only revisit indexed candidates, even if folder watching and periodic scans are off.
    pub async fn process_intake(&self) -> Result<()> {
        self.process_intake_with_timeout(INTAKE_CHECK_TIMEOUT).await
    }

    async fn process_intake_with_timeout(&self, limit: Duration) -> Result<()> {
        let _barrier = self.scan_barrier.read().await;
        let mut groups: HashMap<String, Vec<MediaFile>> = HashMap::new();
        for f in self.db.due_intake_files().await? {
            groups.entry(f.library_id.clone()).or_default().push(f);
        }
        // Let healthy libraries make progress even while another mount is timing out.
        let mut libraries = stream::iter(groups)
            .map(|(id, files)| self.check_library_intake(id, files, limit))
            .buffer_unordered(4);
        while let Some(result) = libraries.next().await {
            if let Err(err) = result {
                warn!(%err, "Could not process library intake");
            }
        }
        Ok(())
    }

    async fn check_library_intake(
        &self,
        id: String,
        files: Vec<MediaFile>,
        limit: Duration,
    ) -> Result<()> {
        let Ok(_lock) = self.library_lock(&id).await.try_lock_owned() else {
            return Ok(());
        };
        let Some(lib) = self.db.get_library(&id).await? else {
            return Ok(());
        };
        let lib = &lib;
        let filter = &ScanFilter::new(&self.db.list_libraries().await?, lib).await;
        // Stop starting new checks on a slow mount after one timeout window. Unstarted
        // rows remain due, and already running probes each get their own full deadline.
        let started = tokio::time::Instant::now();
        let mut checks = stream::iter(files)
            .take_while(|_| std::future::ready(started.elapsed() < limit))
            .map(|f| async move {
                let check = scan_one(
                    &self.db,
                    Some(&self.workers),
                    lib,
                    Path::new(&f.abs_path),
                    &f.relative_path,
                    ScanMode::Due(&f, filter),
                );
                let result = tokio::time::timeout(limit, check)
                    .await
                    .context("Intake source check timed out")
                    .and_then(|result| result);
                (f.id, result)
            })
            .buffer_unordered(lib.scanner_threads as usize);
        while let Some((id, result)) = checks.next().await {
            match result {
                Ok((file, _, _, _)) if file.intake.is_none() => (self.on_scan_done)(),
                Ok(_) => {}
                Err(err) => {
                    warn!(file_id = %id, %err, "Intake check deferred");
                    self.db.retry_intake_later(&id).await?;
                }
            }
        }
        Ok(())
    }

    /// Execute a library scan under the shared scan barrier, re-reading the latest library
    /// definition from SQLite once the barrier is acquired so scans queued behind a live restore
    /// never write using stale pre-restore library settings.
    pub async fn scan_library(&self, library_id: &str, fresh: bool) -> Result<ScanResult> {
        Ok(self.scan_library_outcome(library_id, fresh, false).await?.result)
    }

    pub async fn scan_library_outcome(
        &self,
        library_id: &str,
        fresh: bool,
        rebuild: bool,
    ) -> Result<LibraryScanOutcome> {
        let (cancel, _active_guard) = self.register_scan_handle(library_id);
        let _lock = self.library_lock(library_id).await.lock_owned().await;
        let _scan_guard = self.scan_barrier.read().await;
        let lib = self
            .db
            .get_library(library_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Library not found"))?;
        scan_library_with_cancel(
            &self.db,
            &self.events,
            &lib,
            fresh || rebuild,
            rebuild,
            Some(&self.workers),
            &cancel,
        )
        .await
    }

    /// Index a single newly uploaded source file into `library_id` under the scan barrier.
    pub async fn index_uploaded_file(
        &self,
        library_id: &str,
        abs_path: &Path,
        relative_path: &str,
    ) -> Result<MediaFile> {
        let _lock = self.library_lock(library_id).await.lock_owned().await;
        let _scan_guard = self.scan_barrier.read().await;
        let lib = self
            .db
            .get_library(library_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Library not found"))?;
        ScanFilter::new(&self.db.list_libraries().await?, &lib).await
            .validate_indexed(&lib, abs_path, relative_path).await?;
        let (file, _, _, _) = scan_one(
            &self.db,
            Some(&self.workers),
            &lib,
            abs_path,
            relative_path,
            ScanMode::Library { fresh: false },
        )
        .await?;
        let _ = self.events.send(LiveEvent::FileUpdated {
            file_id: file.id.clone(),
            library_id: file.library_id.clone(),
        });
        (self.on_scan_done)();
        Ok(file)
    }

    /// Scan ONLY a specific file or subdirectory belonging to `library_id` (used by external
    /// `inform` and `autoscan` connectors without triggering a full unrelated library walk).
    pub async fn scan_specific_path(
        &self,
        library_id: &str,
        target: &Path,
        fresh: bool,
    ) -> Result<(ScanResult, Vec<String>)> {
        let _lock = self.library_lock(library_id).await.lock_owned().await;
        let _scan_guard = self.scan_barrier.read().await;
        let all_libs = self.db.list_libraries().await?;
        let lib = all_libs
            .iter()
            .find(|l| l.id == library_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("Library not found"))?;
        let filter = ScanFilter::new(&all_libs, &lib).await;

        let target_canon = tokio::fs::canonicalize(target)
            .await
            .with_context(|| format!("Cannot resolve target '{}'", target.display()))?;
        // A lexical prefix can point outside the library via symlinks or '..'.
        let mut matched_root = None;
        for root in &lib.source_paths {
            if let Ok(canonical) = tokio::fs::canonicalize(root).await {
                if target_canon.starts_with(&canonical) {
                    matched_root = Some(canonical);
                    break;
                }
            }
        }
        let root = matched_root.ok_or_else(|| {
            anyhow::anyhow!("Target is outside library '{}' source paths", lib.name)
        })?;
        let candidates = tokio::task::spawn_blocking(move || -> Result<Vec<_>> {
            let mut files = Vec::new();
            for entry in WalkDir::new(target_canon).follow_root_links(false) {
                let entry = entry?;
                if !entry.file_type().is_file() || !filter.includes(entry.path()) {
                    continue;
                }
                let relative = entry.path().strip_prefix(&root)?.to_string_lossy().replace('\\', "/");
                files.push((entry.into_path(), relative));
            }
            Ok(files)
        })
        .await??;

        let mut res = ScanResult {
            library_id: lib.id.clone(),
            scanned: 0,
            added: 0,
            updated: 0,
            removed: 0,
            errors: 0,
        };
        let mut indexed_paths = Vec::new();
        for (abs_p, rel) in candidates {
            res.scanned += 1;
            match scan_one(
                &self.db,
                Some(&self.workers),
                &lib,
                &abs_p,
                &rel,
                ScanMode::Library { fresh },
            )
            .await
            {
                Ok((file, created, changed, _)) => {
                    if created {
                        res.added += 1;
                    } else if changed {
                        res.updated += 1;
                    }
                    indexed_paths.push(file.abs_path.clone());
                    let _ = self.events.send(LiveEvent::FileUpdated {
                        file_id: file.id,
                        library_id: file.library_id,
                    });
                }
                Err(err) => {
                    warn!(path = %abs_p.display(), %err, "Targeted scan failed");
                    res.errors += 1;
                }
            }
        }
        if res.added > 0 || res.updated > 0 {
            (self.on_scan_done)();
        }
        Ok((res, indexed_paths))
    }

    /// Remove a deleted media file path from library inventory cleanly (for external `inform`
    /// delete events). Does NOT touch disk.
    pub async fn remove_path_from_inventory(
        &self,
        library_id: &str,
        abs_path: &Path,
    ) -> Result<bool> {
        let _lock = self.library_lock(library_id).await.lock_owned().await;
        let _scan_guard = self.scan_barrier.read().await;
        let path_str = abs_path.to_string_lossy().to_string();
        let existing = match self.db.get_file_by_path(&path_str).await? {
            Some(f) => Some(f),
            None => {
                // Also try canonicalized parent + filename
                if let (Some(parent), Some(fname)) = (abs_path.parent(), abs_path.file_name()) {
                    if let Ok(cp) = tokio::fs::canonicalize(parent).await {
                        let alt = cp.join(fname).to_string_lossy().to_string();
                        self.db.get_file_by_path(&alt).await?
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
        };
        let Some(file) = existing else {
            return Ok(false);
        };
        if file.library_id != library_id {
            return Ok(false);
        }
        let deleted = self.db.delete_file_if_idle(&file.id, &file.abs_path).await?;
        if deleted {
            let _ = self.events.send(LiveEvent::FileUpdated {
                file_id: file.id,
                library_id: file.library_id,
            });
        }
        Ok(deleted)
    }

    /// Stop all active folder watchers and acquire the exclusive scan barrier so every in-flight
    /// scan (including watcher-triggered probes) drains to completion and no new scan can start
    /// until the returned guard is dropped.
    pub async fn drain_and_lock_scans(&self) -> tokio::sync::RwLockWriteGuard<'_, ()> {
        {
            let mut guard = self.state.write().await;
            guard.stopped.store(true, Ordering::SeqCst);
            guard.watchers.clear();
        }
        self.scan_barrier.write().await
    }

    pub async fn sync_watchers(self: &Arc<Self>) -> Result<()> {
        let libs = self.db.list_libraries().await?;
        let mut guard = self.state.write().await;
        guard.stopped.store(true, Ordering::SeqCst);
        guard.watchers.clear();
        let gen_stopped = Arc::new(AtomicBool::new(false));
        guard.stopped = gen_stopped.clone();

        for lib in libs {
            if !lib.folder_watch || lib.paused {
                continue;
            }
            let (tx, mut rx) = mpsc::unbounded_channel::<()>();
            let mut watcher = match notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
                if let Ok(ev) = res {
                    if matches!(
                        ev.kind,
                        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
                    ) {
                        let _ = tx.send(());
                    }
                }
            }) {
                Ok(w) => w,
                Err(err) => {
                    warn!(library = %lib.name, error = %err, "Failed to create folder watcher");
                    continue;
                }
            };

            let mut watched_any = false;
            for src in &lib.source_paths {
                let p = Path::new(src);
                if p.exists() {
                    if let Err(err) = watcher.watch(p, RecursiveMode::Recursive) {
                        warn!(path = %p.display(), error = %err, "Failed to watch path");
                    } else {
                        watched_any = true;
                    }
                }
            }

            if watched_any {
                let db_c = self.db.clone();
                let ev_c = self.events.clone();
                let cb = self.on_scan_done.clone();
                let workers = self.workers.clone();
                let manager = Arc::downgrade(self);
                let barrier = self.scan_barrier.clone();
                let stopped = gen_stopped.clone();
                let lib_id = lib.id.clone();
                tokio::spawn(async move {
                    while rx.recv().await.is_some() {
                        tokio::time::sleep(Duration::from_secs(3)).await;
                        while rx.try_recv().is_ok() {}
                        if stopped.load(Ordering::SeqCst) {
                            break;
                        }
                        let Some(manager) = manager.upgrade() else {
                            break;
                        };
                        let _lock = manager.library_lock(&lib_id).await.lock_owned().await;
                        let _scan_guard = barrier.read().await;
                        if stopped.load(Ordering::SeqCst) {
                            break;
                        }
                        if let Ok(Some(fresh_lib)) = db_c.get_library(&lib_id).await {
                            if !fresh_lib.paused && fresh_lib.folder_watch {
                                let (cancel, _active_guard) = manager.register_scan_handle(&lib_id);
                                if let Ok(outcome) = scan_library_with_cancel(
                                    &db_c,
                                    &ev_c,
                                    &fresh_lib,
                                    false,
                                    false,
                                    Some(&workers),
                                    &cancel,
                                )
                                .await
                                {
                                    if !outcome.cancelled
                                        && (outcome.result.added > 0 || outcome.result.updated > 0)
                                    {
                                        (cb)();
                                    }
                                }
                            }
                        }
                    }
                });
                guard.watchers.insert(lib.id.clone(), watcher);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use helm_core::HealthCheckMode;
    use helm_core::{default_container_filter, default_schedule, CreateLibraryRequest, TranscodeProfile};
    use tempfile::TempDir;

    async fn intake_manager(root: &Path) -> Arc<FolderWatchManager> {
        let db = Database::connect(&root.join("helm.db")).await.unwrap();
        let (events, _) = broadcast::channel(32);
        let workers =
            WorkerManager::new(db.clone(), events.clone(), root.to_owned(), "test".into())
                .await
                .unwrap();
        FolderWatchManager::new(db, events, Arc::new(|| {}), workers)
    }

    async fn intake_fixture(delay: u32) -> (TempDir, Arc<FolderWatchManager>, Library, PathBuf) {
        let dir = TempDir::new().unwrap();
        let media = dir.path().join("media");
        std::fs::create_dir(&media).unwrap();
        let manager = intake_manager(dir.path()).await;
        let lib = manager
            .db
            .create_library(
                serde_json::from_value(serde_json::json!({
                    "name": "Intake", "sourcePaths": [media], "cacheDir": dir.path().join("cache"),
                    "folderWatch": false, "scanIntervalSecs": 0, "healthCheckMode": "quick",
                    "intakeDelaySecs": delay, "skipHardlinks": true
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        let file = media.join("clip.mp4");
        (dir, manager, lib, file)
    }

    fn write_clip(path: &Path) {
        assert!(std::process::Command::new("ffmpeg")
            .args([
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=size=32x32:duration=0.2",
                "-c:v",
                "mpeg4"
            ])
            .arg(path)
            .status()
            .unwrap()
            .success());
    }

    async fn assert_blocked(db: &Database, lib: &Library) {
        let ids = std::slice::from_ref(&lib.id);
        assert!(db.claim_next_health_file(ids, &[]).await.unwrap().is_none());
        assert!(db
            .claim_next_transcode_file(ids, &[])
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn growing_source_survives_restart_and_manual_hold_outlasts_release() {
        let (dir, manager, lib, path) = intake_fixture(300).await;
        std::fs::write(&path, b"incomplete").unwrap();
        manager.scan_library(&lib.id, false).await.unwrap();
        let f = manager
            .db
            .get_file_by_path(path.to_str().unwrap())
            .await
            .unwrap()
            .unwrap();
        assert!(f.probe_json.is_none());
        assert_eq!(f.status, FileStatus::Queued);
        assert_eq!(f.health_status, HealthStatus::Queued);
        assert_blocked(&manager.db, &lib).await;
        let deadline = f.intake.unwrap().check_at_ms;
        drop(manager);

        let manager = intake_manager(dir.path()).await;
        manager.scan_library(&lib.id, true).await.unwrap();
        let db = &manager.db;
        assert_eq!(
            db.get_file(&f.id)
                .await
                .unwrap()
                .unwrap()
                .intake
                .unwrap()
                .check_at_ms,
            deadline
        );
        write_clip(&path);
        let grown = manager.rescan(&f, true).await.unwrap();
        assert!(grown.intake.unwrap().check_at_ms > deadline);
        // A release that was waiting for a scan cannot override that scan's newer timer.
        assert!(manager.rescan(&f, true).await.is_err());
        assert_blocked(db, &lib).await;
        assert!(db
            .update_file_status_if_idle(&f.id, FileStatus::Hold, None)
            .await
            .unwrap());
        let released = manager.rescan(&grown, true).await.unwrap();
        assert!(released.probe_json.is_some() && released.intake.is_none());
        assert_eq!(released.original_size_bytes, released.size_bytes);
        assert_eq!(released.status, FileStatus::Hold);
        assert_blocked(db, &lib).await;
        assert!(db
            .update_file_status_if_idle(&f.id, FileStatus::Queued, None)
            .await
            .unwrap());
        let ids = std::slice::from_ref(&lib.id);
        assert!(db.claim_next_health_file(ids, &[]).await.unwrap().is_some());
        assert!(db
            .claim_next_transcode_file(ids, &[])
            .await
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    async fn timed_out_intake_is_retried_without_releasing_either_queue() {
        let (_dir, manager, lib, path) = intake_fixture(300).await;
        write_clip(&path);
        manager.scan_library(&lib.id, false).await.unwrap();
        let db = &manager.db;
        let f = db
            .get_file_by_path(path.to_str().unwrap())
            .await
            .unwrap()
            .unwrap();
        let mut elapsed = f.intake.unwrap();
        elapsed.since_ms -= 600_000;
        elapsed.check_at_ms -= 600_000;
        db.defer_intake(&f.id, f.size_bytes, f.mtime_ms, elapsed, None)
            .await
            .unwrap();

        // Stall scan_one at the file lease without relying on a real network mount.
        let guard = manager.workers.lock_state().await;
        tokio::time::timeout(
            Duration::from_secs(5),
            manager.process_intake_with_timeout(Duration::from_millis(100)),
        )
        .await
        .expect("a stalled check must not block the sweep")
        .unwrap();
        drop(guard);
        let waiting = db.get_file(&f.id).await.unwrap().unwrap();
        let retry = waiting.intake.unwrap();
        assert!(retry.retry && retry.check_at_ms > Utc::now().timestamp_millis());
        assert_eq!(retry.since_ms, elapsed.since_ms);
        assert!(waiting.probe_json.is_none());
        assert_blocked(db, &lib).await;

        // Retry immediately instead of waiting out the 30-second backoff.
        db.defer_intake(&f.id, f.size_bytes, f.mtime_ms, elapsed, None)
            .await
            .unwrap();
        manager.process_intake().await.unwrap();
        let ready = db.get_file(&f.id).await.unwrap().unwrap();
        assert!(ready.intake.is_none() && ready.probe_json.is_some());
    }

    #[tokio::test]
    async fn timer_rechecks_without_scans_and_never_recreates_removed_rows() {
        let (_dir, manager, lib, path) = intake_fixture(5).await;
        write_clip(&path);
        manager.scan_library(&lib.id, false).await.unwrap();
        let db = &manager.db;
        let f = db
            .get_file_by_path(path.to_str().unwrap())
            .await
            .unwrap()
            .unwrap();
        let mut elapsed = f.intake.unwrap();
        elapsed.since_ms -= 10_000;
        elapsed.check_at_ms -= 10_000;
        db.defer_intake(&f.id, f.size_bytes, f.mtime_ms, elapsed, None)
            .await
            .unwrap();
        manager.process_intake().await.unwrap();
        let ready = db.get_file(&f.id).await.unwrap().unwrap();
        assert!(ready.intake.is_none() && ready.probe_json.is_some());
        assert!(db.delete_file_if_idle(&f.id, &f.abs_path).await.unwrap());
        assert!(scan_one(
            db,
            Some(&manager.workers),
            &lib,
            &path,
            &f.relative_path,
            ScanMode::Due(&f, &ScanFilter::new(std::slice::from_ref(&lib), &lib).await)
        )
        .await
        .is_err());
        assert!(db.get_file_by_path(&f.abs_path).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn intake_respects_updated_roots_and_exclusions() {
        let (dir, manager, lib, path) = intake_fixture(300).await;
        write_clip(&path);
        manager.scan_library(&lib.id, false).await.unwrap();
        let db = &manager.db;
        let f = db
            .get_file_by_path(path.to_str().unwrap())
            .await
            .unwrap()
            .unwrap();
        for change in [
            serde_json::json!({ "excludePatterns": ["clip.mp4"], "intakeDelaySecs": 0 }),
            serde_json::json!({ "excludePatterns": [], "sourcePaths": [dir.path().join("other")] }),
        ] {
            db.update_library(&lib.id, serde_json::from_value(change).unwrap())
                .await
                .unwrap();
            manager.process_intake().await.unwrap();
            assert!(manager.rescan(&f, true).await.is_err());
            assert_blocked(db, &lib).await;
            assert!(db
                .get_file(&f.id)
                .await
                .unwrap()
                .unwrap()
                .probe_json
                .is_none());
        }
    }

    #[tokio::test]
    async fn link_added_after_staging_prevents_approval_but_allows_rejection() {
        let (dir, manager, lib, path) = intake_fixture(0).await;
        write_clip(&path);
        manager.scan_library(&lib.id, false).await.unwrap();
        let db = &manager.db;
        let f = db
            .get_file_by_path(path.to_str().unwrap())
            .await
            .unwrap()
            .unwrap();
        let cache = dir.path().join("output.mp4");
        std::fs::copy(&path, &cache).unwrap();
        let cache_fp = helm_worker::staged_identity::compute_staged_fingerprint(&cache)
            .await
            .unwrap();
        db.set_file_staged(
            &f.id,
            cache.to_str().unwrap(),
            f.size_bytes,
            f.size_bytes,
            f.mtime_ms,
            &cache_fp.sha256,
            None,
        )
        .await
        .unwrap();
        let other = dir.path().join("other.mp4");
        std::fs::hard_link(&path, &other).unwrap();
        let workers = &manager.workers;
        let err = workers
            .apply_staging_verdict(&f.id, true)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("hardlinks"));
        manager.scan_library(&lib.id, false).await.unwrap();
        std::fs::remove_file(&other).unwrap();
        let err = workers
            .apply_staging_verdict(&f.id, true)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("intake"));
        assert!(cache.exists());
        workers.apply_staging_verdict(&f.id, false).await.unwrap();
        assert!(path.exists() && !cache.exists());
    }

    #[tokio::test]
    async fn hardlink_blocks_release_and_removal_preserves_unrelated_errors() {
        let (dir, manager, lib, path) = intake_fixture(0).await;
        write_clip(&path);
        let other = dir.path().join("other.mp4");
        std::fs::hard_link(&path, &other).unwrap();
        manager.scan_library(&lib.id, false).await.unwrap();
        let db = &manager.db;
        let f = db
            .get_file_by_path(path.to_str().unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(f.intake.unwrap().hardlinks, Some(2));
        assert!(f.probe_json.is_none());
        assert!(manager.rescan(&f, true).await.unwrap().intake.is_some());
        assert_blocked(db, &lib).await;
        std::fs::remove_file(&other).unwrap();
        let ready = manager.rescan(&f, false).await.unwrap();
        assert!(ready.intake.is_none() && ready.probe_json.is_some());

        db.update_file_status_if_idle(&f.id, FileStatus::Error, Some("encoder"))
            .await
            .unwrap();
        std::fs::hard_link(&path, &other).unwrap();
        manager.scan_library(&lib.id, false).await.unwrap();
        assert_blocked(db, &lib).await;
        std::fs::remove_file(&other).unwrap();
        let unchanged = manager.rescan(&ready, false).await.unwrap();
        assert_eq!(unchanged.status, FileStatus::Error);
        assert_eq!(unchanged.last_error.as_deref(), Some("encoder"));
    }

    #[tokio::test]
    async fn scan_skips_nested_cache_and_preserves_files_on_missing_root() {
        let tmp = TempDir::new().unwrap();
        let db = Database::connect(&tmp.path().join("helm.db")).await.unwrap();
        let (tx, _) = broadcast::channel(32);

        let media_root = tmp.path().join("media");
        let nested_cache = media_root.join("cache");
        std::fs::create_dir_all(&nested_cache).unwrap();

        // Write a fake cache file inside media/cache that should NEVER be scanned
        std::fs::write(nested_cache.join("helm-1234.mkv"), b"not a real movie").unwrap();

        let lib = db
            .create_library(CreateLibraryRequest {
                name: "TestLib".into(),
                source_paths: vec![media_root.to_string_lossy().to_string()],
                cache_dir: nested_cache.to_string_lossy().to_string(),
                output_dir: None,
                container_filter: default_container_filter(),
                exclude_patterns: vec![],
                folder_watch: false,
                scan_interval_secs: 3600,
                intake_delay_secs: 0,
                skip_hardlinks: false,
                scan_on_start: false,
                scanner_threads: 4,
                paused: false,
                staging_mode: true,
                max_staged_files: 0,
                min_cache_free_mib: 0,
                staging_auto_expire_hours: 0,
                staging_expire_action: helm_core::StagingExpireAction::Reject,
                quarantine_dir: None,
                auto_quarantine_corrupted: false,
                schedule: default_schedule(),
                health_check_mode: HealthCheckMode::Quick,
                health_check_gpu: false,
                health_check_policy: None,
                transcode_profile: TranscodeProfile::default(),
                flow_id: None,
                priority: 0,
                queue_order: None,
                required_node_tags: vec![],
                variables: std::collections::BTreeMap::new(),
            })
            .await
            .unwrap();

        let res = scan_library(&db, &tx, &lib, false).await.unwrap();
        assert_eq!(res.scanned, 0, "nested cache_dir must be excluded from scan");

        // Insert a pre-existing DB file under media_root, then remove media_root (simulating NAS disconnect)
        db.upsert_scanned_file(UpsertScannedFile {
            library_id: lib.id.clone(),
            abs_path: media_root.join("movie.mkv").to_string_lossy().to_string(),
            relative_path: "movie.mkv".into(),
            file_name: "movie.mkv".into(),
            extension: "mkv".into(),
            size_bytes: 1000,
            mtime_ms: 1000,
            initial_status: FileStatus::Completed,
            initial_health_status: HealthStatus::Healthy,
            container: Some("matroska".into()),
            video_codec: Some("hevc".into()),
            video_width: Some(1920),
            video_height: Some(1080),
            video_bit_depth: Some(8),
            hdr_format: None,
            audio_codecs: vec![],
            subtitle_codecs: vec![],
            duration_secs: Some(60.0),
            bitrate_bps: Some(1000),
            probe_json: Some(serde_json::json!({})),
        })
        .await
        .unwrap();

        std::fs::remove_dir_all(&media_root).unwrap();
        let outage_res = scan_library(&db, &tx, &lib, false).await.unwrap();
        assert_eq!(outage_res.removed, 0, "missing root must NOT delete DB records");
        let files = db
            .list_files(helm_db::FileQuery {
                library_id: Some(lib.id.clone()),
                limit: 10,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(files.total, 1);
    }

    #[tokio::test]
    async fn another_library_output_dir_does_not_empty_downstream_source_library() {
        let tmp = TempDir::new().unwrap();
        let db = Database::connect(&tmp.path().join("helm.db")).await.unwrap();
        let (tx, _) = broadcast::channel(32);

        let src_a = tmp.path().join("raw");
        let converted = tmp.path().join("converted");
        let cache_a = tmp.path().join("cache_a");
        let cache_b = tmp.path().join("cache_b");
        std::fs::create_dir_all(&src_a).unwrap();
        std::fs::create_dir_all(&converted).unwrap();
        std::fs::create_dir_all(&cache_a).unwrap();
        std::fs::create_dir_all(&cache_b).unwrap();

        // Create a real tiny valid video in /converted
        let sample = converted.join("clip.mkv");
        let gen = tokio::process::Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=black:s=64x64:d=0.5",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
            ])
            .arg(&sample)
            .output()
            .await
            .unwrap();
        assert!(gen.status.success());

        // Library A writes outputs to `converted`
        let _lib_a = db
            .create_library(CreateLibraryRequest {
                name: "LibA".into(),
                source_paths: vec![src_a.to_string_lossy().to_string()],
                cache_dir: cache_a.to_string_lossy().to_string(),
                output_dir: Some(converted.to_string_lossy().to_string()),
                container_filter: default_container_filter(),
                exclude_patterns: vec![],
                folder_watch: false,
                scan_interval_secs: 3600,
                intake_delay_secs: 0,
                skip_hardlinks: false,
                scan_on_start: false,
                scanner_threads: 4,
                paused: false,
                staging_mode: true,
                max_staged_files: 0,
                min_cache_free_mib: 0,
                staging_auto_expire_hours: 0,
                staging_expire_action: helm_core::StagingExpireAction::Reject,
                quarantine_dir: None,
                auto_quarantine_corrupted: false,
                schedule: default_schedule(),
                health_check_mode: HealthCheckMode::Quick,
                health_check_gpu: false,
                health_check_policy: None,
                transcode_profile: TranscodeProfile::default(),
                flow_id: None,
                priority: 0,
                queue_order: None,
                required_node_tags: vec![],
                variables: std::collections::BTreeMap::new(),
            })
            .await
            .unwrap();

        // Library B explicitly uses `converted` as its source
        let lib_b = db
            .create_library(CreateLibraryRequest {
                name: "LibB".into(),
                source_paths: vec![converted.to_string_lossy().to_string()],
                cache_dir: cache_b.to_string_lossy().to_string(),
                output_dir: None,
                container_filter: default_container_filter(),
                exclude_patterns: vec![],
                folder_watch: false,
                scan_interval_secs: 3600,
                intake_delay_secs: 0,
                skip_hardlinks: false,
                scan_on_start: false,
                scanner_threads: 4,
                paused: false,
                staging_mode: true,
                max_staged_files: 0,
                min_cache_free_mib: 0,
                staging_auto_expire_hours: 0,
                staging_expire_action: helm_core::StagingExpireAction::Reject,
                quarantine_dir: None,
                auto_quarantine_corrupted: false,
                schedule: default_schedule(),
                health_check_mode: HealthCheckMode::Quick,
                health_check_gpu: false,
                health_check_policy: None,
                transcode_profile: TranscodeProfile::default(),
                flow_id: None,
                priority: 0,
                queue_order: None,
                required_node_tags: vec![],
                variables: std::collections::BTreeMap::new(),
            })
            .await
            .unwrap();

        let res = scan_library(&db, &tx, &lib_b, false).await.unwrap();
        assert_eq!(res.scanned, 1);
        assert_eq!(res.added, 1);
    }

    #[tokio::test]
    async fn fresh_scan_rebuilds_idle_decisions_and_protects_staged_quarantined_and_ledger() {
        let dir = TempDir::new().unwrap();
        let media = dir.path().join("media");
        std::fs::create_dir(&media).unwrap();
        let manager = intake_manager(dir.path()).await;
        let lib = manager
            .db
            .create_library(
                serde_json::from_value(serde_json::json!({
                    "name": "FreshLib",
                    "sourcePaths": [media],
                    "cacheDir": dir.path().join("cache"),
                    "folderWatch": false,
                    "scanIntervalSecs": 0,
                    "healthCheckMode": "quick",
                    "intakeDelaySecs": 0,
                    "skipHardlinks": false
                }))
                .unwrap(),
            )
            .await
            .unwrap();

        let idle_clip = media.join("idle.mp4");
        let staged_clip = media.join("staged.mp4");
        let excluded_clip = media.join("sample_excluded.mp4");
        write_clip(&idle_clip);
        write_clip(&staged_clip);
        write_clip(&excluded_clip);

        manager.scan_library(&lib.id, false).await.unwrap();
        let db = &manager.db;
        let idle = db
            .get_file_by_path(idle_clip.to_str().unwrap())
            .await
            .unwrap()
            .unwrap();
        let staged = db
            .get_file_by_path(staged_clip.to_str().unwrap())
            .await
            .unwrap()
            .unwrap();

        // Mark idle file with prior decisions and priority, mark staged file as staged,
        // and record a storage ledger entry.
        db.update_file_status(&idle.id, FileStatus::Completed, Some("old error"))
            .await
            .unwrap();
        db.update_file_health(&idle.id, HealthStatus::Healthy, None)
            .await
            .unwrap();
        db.update_file_queue_priority(&idle.id, 200).await.unwrap();
        assert!(db.update_file_fingerprint_if_unchanged(&idle.id, idle.size_bytes,
            idle.mtime_ms, Some("old-inode"), Some("old-hash"), Some("full")).await.unwrap());
        db.set_file_staged(
            &staged.id,
            dir.path().join("cache/staged.mp4").to_str().unwrap(),
            500,
            staged.size_bytes,
            staged.mtime_ms,
            &"a".repeat(64),
            None,
        )
        .await
        .unwrap();
        db.record_storage_adjustment("fresh-ledger", &lib.id, 10_000, 4_000)
            .await
            .unwrap();

        // Add exclude pattern for sample_excluded.mp4 before fresh rebuild.
        db.update_library(
            &lib.id,
            serde_json::from_value(serde_json::json!({
                "excludePatterns": ["sample_excluded"]
            }))
            .unwrap(),
        )
        .await
        .unwrap();

        // A routine re-probe must preserve prior decisions and manual priority.
        manager.scan_library(&lib.id, true).await.unwrap();
        let before = db.get_file(&idle.id).await.unwrap().unwrap();
        assert_eq!(before.queue_priority, 200);
        assert_eq!(before.health_status, HealthStatus::Healthy);

        let outcome = manager.scan_library_outcome(&lib.id, true, true).await.unwrap();
        assert!(!outcome.cancelled);
        assert_eq!(outcome.skipped_protected, 1);
        assert_eq!(outcome.result.removed, 1);

        // Idle file decisions were rebuilt cleanly.
        let rebuilt = db.get_file(&idle.id).await.unwrap().unwrap();
        assert_eq!(rebuilt.status, FileStatus::Queued);
        assert_eq!(rebuilt.health_status, HealthStatus::Queued);
        assert!(rebuilt.last_error.is_none());
        assert_eq!(rebuilt.queue_priority, 0);

        // Staged file survived untouched.
        let rebuilt = db.list_files_for_duplicate_scan(Some(&lib.id)).await.unwrap()
            .into_iter().find(|row| row.0 == idle.id).unwrap();
        assert_eq!((rebuilt.4, rebuilt.5), (None, None));
        let staged_after = db.get_file(&staged.id).await.unwrap().unwrap();
        assert_eq!(staged_after.status, FileStatus::Staged);
        assert!(staged_after.staged_cache_path.is_some());

        // Excluded file removed from index ONLY; media file remains untouched on disk.
        assert!(db
            .get_file_by_path(excluded_clip.to_str().unwrap())
            .await
            .unwrap()
            .is_none());
        assert!(excluded_clip.exists());

        // Storage ledger preserved.
        let ledger = db
            .storage_report(None, Some(&lib.id), None, None)
            .await
            .unwrap();
        assert_eq!(ledger.space_saved_bytes, 6_000);
    }

    #[tokio::test]
    async fn cancelling_active_scan_preserves_prior_index() {
        let dir = TempDir::new().unwrap();
        let media = dir.path().join("media");
        std::fs::create_dir(&media).unwrap();
        let manager = intake_manager(dir.path()).await;
        let lib = manager
            .db
            .create_library(
                serde_json::from_value(serde_json::json!({
                    "name": "CancelLib",
                    "sourcePaths": [media],
                    "cacheDir": dir.path().join("cache"),
                    "folderWatch": false,
                    "scanIntervalSecs": 0,
                    "healthCheckMode": "quick",
                    "scannerThreads": 1,
                    "intakeDelaySecs": 0
                }))
                .unwrap(),
            )
            .await
            .unwrap();

        let existing = media.join("existing.mp4");
        write_clip(&existing);
        manager.scan_library(&lib.id, false).await.unwrap();
        let existing_row = manager
            .db
            .get_file_by_path(existing.to_str().unwrap())
            .await
            .unwrap()
            .unwrap();
        manager
            .db
            .update_file_status(&existing_row.id, FileStatus::Completed, None)
            .await
            .unwrap();

        // Remove existing.mp4 from disk and add 12 clips so a real fresh scan has work to probe.
        std::fs::remove_file(&existing).unwrap();
        for i in 0..12 {
            write_clip(&media.join(format!("clip-{i:02}.mp4")));
        }

        // Hold library_lock briefly so we deterministically cancel while the scan is registered
        // as active, then verify prior index (existing.mp4) survives intact.
        let hold_lock = manager.library_lock(&lib.id).await.lock_owned().await;
        let mgr_c = manager.clone();
        let lid_c = lib.id.clone();
        let scan_task = tokio::spawn(async move { mgr_c.scan_library_outcome(&lid_c, true, true).await });

        // Wait until the scan is registered as active.
        for _ in 0..50 {
            if manager.active_scan_library_ids().contains(&lib.id) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(manager.cancel_scan(&lib.id));
        drop(hold_lock);

        let outcome = scan_task.await.unwrap().unwrap();
        assert!(outcome.cancelled);
        assert_eq!(outcome.result.removed, 0);

        // Prior index record MUST still exist and remain Completed.
        let survived = manager.db.get_file(&existing_row.id).await.unwrap().unwrap();
        assert_eq!(survived.status, FileStatus::Completed);
        assert!(manager.active_scan_library_ids().is_empty());
    }
}
