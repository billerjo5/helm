use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use anyhow::Result;
use helm_core::{FileStatus, HealthCheckMode, HealthStatus, Library, LiveEvent, ScanResult};
use helm_db::{Database, UpsertScannedFile};
use helm_media::probe_file;
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::{broadcast, mpsc, RwLock, Semaphore};
use tracing::{info, warn};
use walkdir::WalkDir;

pub async fn scan_library(
    db: &Database,
    events: &broadcast::Sender<LiveEvent>,
    lib: &Library,
    fresh: bool,
) -> Result<ScanResult> {
    let _ = events.send(LiveEvent::ScanStatus {
        library_id: lib.id.clone(),
        running: true,
        scanned: 0,
        added: 0,
        message: format!("Scanning {}...", lib.name),
    });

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

    let discovered: Vec<(PathBuf, String, i64, i64)> = tokio::task::spawn_blocking(move || {
        let mut out = Vec::new();
        for root_str in &source_paths {
            let root = PathBuf::from(root_str);
            if !root.exists() {
                continue;
            }
            for entry in WalkDir::new(&root).follow_links(false).into_iter().flatten() {
                if !entry.file_type().is_file() {
                    continue;
                }
                let path = entry.path();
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
        }
        out
    })
    .await?;

    let existing_rows = db.list_library_file_paths(&lib.id).await?;
    let existing_map: HashMap<String, (String, i64, i64)> = existing_rows
        .into_iter()
        .map(|(id, p, sz, mt)| (p, (id, sz, mt)))
        .collect();

    let mut seen_paths = HashSet::new();
    let mut to_probe = Vec::new();

    for (path, rel, size, mtime_ms) in &discovered {
        let abs = path.to_string_lossy().to_string();
        seen_paths.insert(abs.clone());
        let needs_probe = match existing_map.get(&abs) {
            None => true,
            Some((_, old_sz, old_mt)) => fresh || *old_sz != *size || *old_mt != *mtime_ms,
        };
        if needs_probe {
            to_probe.push((path.clone(), abs, rel.clone(), *size, *mtime_ms));
        }
    }

    // Remove DB records for files no longer on disk
    let mut removed = 0usize;
    for (abs_path, (id, _, _)) in &existing_map {
        if !seen_paths.contains(abs_path) {
            if db.delete_file(id).await.unwrap_or(false) {
                removed += 1;
            }
        }
    }

    let sem = Arc::new(Semaphore::new(4));
    let mut handles = Vec::new();
    let initial_status = if lib.transcode_profile.enabled {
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

pub struct FolderWatchManager {
    watchers: RwLock<HashMap<String, RecommendedWatcher>>,
    db: Database,
    events: broadcast::Sender<LiveEvent>,
    on_scan_done: Arc<dyn Fn() + Send + Sync>,
}

impl FolderWatchManager {
    pub fn new(
        db: Database,
        events: broadcast::Sender<LiveEvent>,
        on_scan_done: Arc<dyn Fn() + Send + Sync>,
    ) -> Arc<Self> {
        Arc::new(Self {
            watchers: RwLock::new(HashMap::new()),
            db,
            events,
            on_scan_done,
        })
    }

    pub async fn sync_watchers(self: &Arc<Self>) -> Result<()> {
        let libs = self.db.list_libraries().await?;
        let mut guard = self.watchers.write().await;
        guard.clear();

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
                let lib_id = lib.id.clone();
                tokio::spawn(async move {
                    while rx.recv().await.is_some() {
                        // Debounce burst filesystem events
                        tokio::time::sleep(Duration::from_secs(3)).await;
                        while rx.try_recv().is_ok() {}
                        if let Ok(Some(fresh_lib)) = db_c.get_library(&lib_id).await {
                            if !fresh_lib.paused && fresh_lib.folder_watch {
                                if let Ok(res) = scan_library(&db_c, &ev_c, &fresh_lib, false).await {
                                    if res.added > 0 || res.updated > 0 {
                                        (cb)();
                                    }
                                }
                            }
                        }
                    }
                });
                guard.insert(lib.id.clone(), watcher);
            }
        }
        Ok(())
    }
}
