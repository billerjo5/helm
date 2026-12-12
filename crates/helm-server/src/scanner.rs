use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use anyhow::Result;
use helm_core::{FileStatus, HealthCheckMode, HealthStatus, Library, LiveEvent, ScanResult};
use helm_db::{Database, UpsertScannedFile};
use helm_media::probe_file;
use helm_worker::WorkerManager;
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::{broadcast, mpsc, RwLock, Semaphore};
use tracing::{info, warn};
use walkdir::WalkDir;

fn collect_excluded_dirs(all_libraries: &[Library], current_lib: &Library) -> Vec<PathBuf> {
    let mut out = Vec::new();
    // Always exclude every library's cache_dir and quarantine_dir so transcode temp/staged
    // files and isolated corrupted files are never indexed.
    for l in all_libraries {
        if !l.cache_dir.trim().is_empty() {
            let p = PathBuf::from(l.cache_dir.trim());
            if let Ok(canon) = std::fs::canonicalize(&p) {
                out.push(canon);
            }
            out.push(p);
        }
        if let Some(q_dir) = l.quarantine_dir.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let p = PathBuf::from(q_dir);
            if let Ok(canon) = std::fs::canonicalize(&p) {
                out.push(canon);
            }
            out.push(p);
        }
    }
    // Only exclude THIS library's own output_dir (if nested inside its own source_paths).
    // Never exclude another library's output_dir, since a downstream library may explicitly
    // use that folder as its source_path.
    if let Some(out_dir) = &current_lib.output_dir {
        if !out_dir.trim().is_empty() {
            let p = PathBuf::from(out_dir.trim());
            if let Ok(canon) = std::fs::canonicalize(&p) {
                out.push(canon);
            }
            out.push(p);
        }
    }
    out
}

fn is_under_any_dir(path: &Path, dirs: &[PathBuf]) -> bool {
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
    let _ = events.send(LiveEvent::ScanStatus {
        library_id: lib.id.clone(),
        running: true,
        scanned: 0,
        added: 0,
        message: format!("Scanning {}...", lib.name),
    });

    // Exclude all libraries' cache_dir paths and only this library's own output_dir.
    let all_libs = db.list_libraries().await.unwrap_or_else(|_| vec![lib.clone()]);
    let excluded_dirs = collect_excluded_dirs(&all_libs, lib);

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
    let source_paths = lib.source_paths.clone();

    let (discovered, healthy_roots): (Vec<(PathBuf, String, i64, i64)>, Vec<PathBuf>) =
        tokio::task::spawn_blocking(move || {
            let mut out = Vec::new();
            let mut healthy = Vec::new();

            for root_str in &source_paths {
                let root = PathBuf::from(root_str);
                if !root.is_dir() {
                    warn!(
                        root = %root.display(),
                        "Source root is missing or not a directory; preserving existing DB records for this root"
                    );
                    continue;
                }
                if is_under_any_dir(&root, &excluded_dirs) {
                    warn!(
                        root = %root.display(),
                        "Source root overlaps an excluded cache/output directory; skipping without deleting existing DB records"
                    );
                    continue;
                }

                let mut had_walk_error = false;
                let walker = WalkDir::new(&root).follow_links(false).into_iter();
                let filtered = walker.filter_entry(|entry| {
                    // Never descend into any library's cache_dir or output_dir
                    if entry.depth() > 0 && is_under_any_dir(entry.path(), &excluded_dirs) {
                        return false;
                    }
                    true
                });

                for entry_res in filtered {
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
                    if is_under_any_dir(path, &excluded_dirs) {
                        continue;
                    }
                    let name_lower = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("")
                        .to_lowercase();
                    if name_lower.starts_with('.') || name_lower.ends_with(".helm.tmp") {
                        continue;
                    }
                    let ext = path
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("")
                        .to_lowercase();
                    if !exts.is_empty() && !exts.contains(&ext) {
                        continue;
                    }
                    let full_lower = path.to_string_lossy().to_lowercase();
                    if excludes.iter().any(|pat| full_lower.contains(pat)) {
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
                        .unwrap_or_else(|_| name_lower.clone());
                    out.push((path.to_path_buf(), rel, size, mtime_ms));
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
            (out, healthy)
        })
        .await?;

    let existing_rows = db.list_library_file_paths(&lib.id).await?;
    let existing_map: HashMap<String, (String, i64, i64, bool)> = existing_rows
        .into_iter()
        .map(|(id, p, sz, mt, is_q)| (p, (id, sz, mt, is_q)))
        .collect();

    let mut seen_paths = HashSet::new();
    let mut to_probe = Vec::new();

    for (path, rel, size, mtime_ms) in &discovered {
        let abs = path.to_string_lossy().to_string();
        seen_paths.insert(abs.clone());
        let needs_probe = match existing_map.get(&abs) {
            None => true,
            Some((_, _, _, true)) => {
                // Record is currently quarantined; do not overwrite its quarantine metadata.
                false
            }
            Some((_, old_sz, old_mt, false)) => fresh || *old_sz != *size || *old_mt != *mtime_ms,
        };
        if needs_probe {
            to_probe.push((path.clone(), abs, rel.clone(), *size, *mtime_ms));
        }
    }

    // ONLY delete unseen DB records whose paths belong to roots that completed an error-free walk.
    // Never prune quarantined records, files currently leased/active in a worker, or rows that
    // transitioned to processing/quarantined concurrently (`delete_file_if_idle`).
    let mut removed = 0usize;
    for (abs_path, (id, _, _, is_quarantined)) in &existing_map {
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
            let Ok(lease) = workers.acquire_file_lease(id).await else { continue };
            Some(lease)
        } else {
            None
        };
        if matches!(tokio::fs::symlink_metadata(path).await, Err(e) if e.kind() == std::io::ErrorKind::NotFound)
            && db.delete_file_if_idle(id, abs_path).await?
        {
            removed += 1;
        }
    }

    let sem = Arc::new(Semaphore::new(4));
    let mut handles = Vec::new();
    let initial_status = if lib.transcode_profile.enabled
        || lib.flow_id.as_deref().is_some_and(|s| !s.trim().is_empty())
    {
        FileStatus::Queued
    } else {
        FileStatus::Skipped
    };
    let initial_health = if lib.health_check_mode == HealthCheckMode::Off {
        HealthStatus::Unscanned
    } else {
        HealthStatus::Queued
    };

    for (path, abs, rel, size, mtime_ms) in to_probe {
        let permit = sem.clone().acquire_owned().await?;
        let db_c = db.clone();
        let lib_id = lib.id.clone();
        handles.push(tokio::spawn(async move {
            let _permit = permit;
            let file_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();
            let extension = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_lowercase();

            match probe_file(&path).await {
                Ok(p) => {
                    let res = db_c
                        .upsert_scanned_file(UpsertScannedFile {
                            library_id: lib_id,
                            abs_path: abs,
                            relative_path: rel,
                            file_name,
                            extension,
                            size_bytes: size,
                            mtime_ms,
                            initial_status,
                            initial_health_status: initial_health,
                            container: p.container,
                            video_codec: p.video_codec,
                            video_width: p.video_width,
                            video_height: p.video_height,
                            video_bit_depth: p.video_bit_depth,
                            hdr_format: p.hdr_format,
                            audio_codecs: p.audio_codecs,
                            subtitle_codecs: p.subtitle_codecs,
                            duration_secs: p.duration_secs,
                            bitrate_bps: p.bitrate_bps,
                            probe_json: Some(p.raw_json),
                        })
                        .await;
                    match res {
                        Ok((_, inserted)) => (inserted, true, false),
                        Err(err) => {
                            warn!(error = %err, "db upsert failed during scan");
                            (false, false, true)
                        }
                    }
                }
                Err(err) => {
                    warn!(path = %path.display(), error = %err, "ffprobe failed during scan");
                    let _ = db_c
                        .upsert_scanned_file(UpsertScannedFile {
                            library_id: lib_id,
                            abs_path: abs,
                            relative_path: rel,
                            file_name,
                            extension,
                            size_bytes: size,
                            mtime_ms,
                            initial_status: FileStatus::Error,
                            initial_health_status: HealthStatus::Error,
                            container: None,
                            video_codec: None,
                            video_width: None,
                            video_height: None,
                            video_bit_depth: None,
                            hdr_format: None,
                            audio_codecs: vec![],
                            subtitle_codecs: vec![],
                            duration_secs: None,
                            bitrate_bps: None,
                            probe_json: None,
                        })
                        .await;
                    (false, false, true)
                }
            }
        }));
    }

    let mut added = 0usize;
    let mut updated = 0usize;
    let mut errors = 0usize;
    for h in handles {
        if let Ok((ins, ok, is_err)) = h.await {
            if is_err {
                errors += 1;
            } else if ins {
                added += 1;
            } else if ok {
                updated += 1;
            }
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
        scanned = result.scanned,
        added = result.added,
        updated = result.updated,
        removed = result.removed,
        errors = result.errors,
        "Library scan completed"
    );

    let _ = events.send(LiveEvent::ScanStatus {
        library_id: lib.id.clone(),
        running: false,
        scanned: result.scanned,
        added: result.added,
        message: format!(
            "Scan finished: {} files ({} added, {} updated, {} removed)",
            result.scanned, result.added, result.updated, result.removed
        ),
    });

    Ok(result)
}

struct WatcherGeneration {
    watchers: HashMap<String, RecommendedWatcher>,
    stopped: Arc<AtomicBool>,
}

pub struct FolderWatchManager {
    state: RwLock<WatcherGeneration>,
    /// Shared/exclusive barrier synchronizing all library scans (manual, periodic, automation,
    /// and folder-watcher triggered) against live database restore.
    scan_barrier: Arc<RwLock<()>>,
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
            db,
            events,
            on_scan_done,
            workers,
        })
    }

    /// Execute a library scan under the shared scan barrier, re-reading the latest library
    /// definition from SQLite once the barrier is acquired so scans queued behind a live restore
    /// never write using stale pre-restore library settings.
    pub async fn scan_library(&self, library_id: &str, fresh: bool) -> Result<ScanResult> {
        let _scan_guard = self.scan_barrier.read().await;
        let lib = self
            .db
            .get_library(library_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Library not found"))?;
        scan_library_with_workers(
            &self.db,
            &self.events,
            &lib,
            fresh,
            Some(&self.workers),
        )
        .await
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
                        let _scan_guard = barrier.read().await;
                        if stopped.load(Ordering::SeqCst) {
                            break;
                        }
                        if let Ok(Some(fresh_lib)) = db_c.get_library(&lib_id).await {
                            if !fresh_lib.paused && fresh_lib.folder_watch {
                                if let Ok(res) = scan_library_with_workers(
                                    &db_c,
                                    &ev_c,
                                    &fresh_lib,
                                    false,
                                    Some(&workers),
                                )
                                .await
                                {
                                    if res.added > 0 || res.updated > 0 {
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
    use helm_core::{default_container_filter, default_schedule, CreateLibraryRequest, TranscodeProfile};
    use tempfile::TempDir;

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
                paused: false,
                staging_mode: true,
                staging_auto_expire_hours: 0,
                staging_expire_action: helm_core::StagingExpireAction::Reject,
                quarantine_dir: None,
                auto_quarantine_corrupted: false,
                schedule: default_schedule(),
                health_check_mode: HealthCheckMode::Quick,
                transcode_profile: TranscodeProfile::default(),
                flow_id: None,
                priority: 0,
                queue_order: None,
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
                paused: false,
                staging_mode: true,
                staging_auto_expire_hours: 0,
                staging_expire_action: helm_core::StagingExpireAction::Reject,
                quarantine_dir: None,
                auto_quarantine_corrupted: false,
                schedule: default_schedule(),
                health_check_mode: HealthCheckMode::Quick,
                transcode_profile: TranscodeProfile::default(),
                flow_id: None,
                priority: 0,
                queue_order: None,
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
                paused: false,
                staging_mode: true,
                staging_auto_expire_hours: 0,
                staging_expire_action: helm_core::StagingExpireAction::Reject,
                quarantine_dir: None,
                auto_quarantine_corrupted: false,
                schedule: default_schedule(),
                health_check_mode: HealthCheckMode::Quick,
                transcode_profile: TranscodeProfile::default(),
                flow_id: None,
                priority: 0,
                queue_order: None,
            })
            .await
            .unwrap();

        let res = scan_library(&db, &tx, &lib_b, false).await.unwrap();
        assert_eq!(res.scanned, 1);
        assert_eq!(res.added, 1);
    }
}
