use std::path::{Path, PathBuf};

use axum::extract::{Query, State};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{ApiError, ApiResult, AppState};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InformEventItem {
    #[serde(alias = "action", alias = "type")]
    pub event: String,
    #[serde(alias = "filePath", alias = "file")]
    pub path: String,
    pub library_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum InformPayload {
    Batch { events: Vec<InformEventItem> },
    Single(InformEventItem),
}

async fn resolve_library_for_path(
    state: &AppState,
    path: &Path,
    explicit_library_id: Option<&str>,
) -> Result<String, ApiError> {
    if let Some(lid) = explicit_library_id.map(str::trim).filter(|s| !s.is_empty()) {
        if state.db.get_library(lid).await?.is_some() {
            return Ok(lid.to_string());
        }
        return Err(ApiError::not_found(format!("Library '{lid}' not found")));
    }

    let canon = tokio::fs::canonicalize(path)
        .await
        .unwrap_or_else(|_| path.to_path_buf());
    let parent_canon = path
        .parent()
        .and_then(|p| std::fs::canonicalize(p).ok())
        .map(|cp| match path.file_name() {
            Some(f) => cp.join(f),
            None => cp,
        });

    let libs = state.db.list_libraries().await?;
    // Pick the longest matching source_path prefix so nested libraries resolve unambiguously
    let mut best: Option<(usize, String)> = None;
    for lib in libs {
        for root_str in &lib.source_paths {
            let root = PathBuf::from(root_str);
            let root_canon = tokio::fs::canonicalize(&root)
                .await
                .unwrap_or_else(|_| root.clone());
            let matches = path == root
                || path.starts_with(&root)
                || canon == root_canon
                || canon.starts_with(&root_canon)
                || parent_canon
                    .as_ref()
                    .is_some_and(|pc| pc == &root_canon || pc.starts_with(&root_canon));
            if matches {
                let len = root_canon.as_os_str().len();
                if best.as_ref().is_none_or(|(bl, _)| len > *bl) {
                    best = Some((len, lib.id.clone()));
                }
            }
        }
    }

    best.map(|(_, id)| id).ok_or_else(|| {
        ApiError::not_found(format!(
            "No configured library owns path '{}'",
            path.display()
        ))
    })
}

/// External path-event intake for Sonarr and Radarr custom scripts.
/// Handles `add`, `change` (update/modify), and `delete` (remove) events so inventory converges
/// immediately without scanning unrelated libraries.
pub async fn external_inform(
    State(state): State<AppState>,
    Json(payload): Json<InformPayload>,
) -> ApiResult<Value> {
    let items = match payload {
        InformPayload::Single(item) => vec![item],
        InformPayload::Batch { events } => events,
    };
    if items.is_empty() {
        return Err(ApiError::bad_request("At least one inform event is required"));
    }

    let mut processed = Vec::new();
    let mut added = 0usize;
    let mut updated = 0usize;
    let mut removed = 0usize;

    for item in items {
        let raw_path = item.path.trim();
        if raw_path.is_empty() {
            return Err(ApiError::bad_request("Inform event path cannot be empty"));
        }
        let target = PathBuf::from(raw_path);
        let library_id =
            resolve_library_for_path(&state, &target, item.library_id.as_deref()).await?;
        let action = item.event.trim().to_ascii_lowercase();
        match action.as_str() {
            "add" | "added" | "create" | "created" | "change" | "changed" | "modify"
            | "modified" | "update" | "updated" => {
                let fresh = matches!(
                    action.as_str(),
                    "change" | "changed" | "modify" | "modified" | "update" | "updated"
                );
                let (res, paths) = state
                    .watchers
                    .scan_specific_path(&library_id, &target, fresh)
                    .await
                    .map_err(|e| ApiError::bad_request(e.to_string()))?;
                added += res.added;
                updated += res.updated;
                processed.push(json!({
                    "event": action,
                    "path": raw_path,
                    "libraryId": library_id,
                    "scanned": res.scanned,
                    "added": res.added,
                    "updated": res.updated,
                    "paths": paths,
                }));
            }
            "delete" | "deleted" | "remove" | "removed" | "unlink" => {
                let was_removed = state
                    .watchers
                    .remove_path_from_inventory(&library_id, &target)
                    .await
                    .map_err(|e| ApiError::bad_request(e.to_string()))?;
                if was_removed {
                    removed += 1;
                }
                processed.push(json!({
                    "event": "delete",
                    "path": raw_path,
                    "libraryId": library_id,
                    "removed": was_removed,
                }));
            }
            other => {
                return Err(ApiError::bad_request(format!(
                    "Unsupported inform event '{other}'; expected add, change, or delete"
                )));
            }
        }
    }

    Ok(Json(json!({
        "ok": true,
        "added": added,
        "updated": updated,
        "removed": removed,
        "results": processed,
    })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoscanQuery {
    pub dir: Option<String>,
    pub path: Option<String>,
    pub library_id: Option<String>,
    pub fresh: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoscanBody {
    #[serde(alias = "dir", alias = "filepath", alias = "filePath")]
    pub path: Option<String>,
    pub library_id: Option<String>,
    pub fresh: Option<bool>,
}

/// Targeted external scan endpoint for Autoscan triggers.
/// Indexes ONLY the requested file or directory within its owning library.
pub async fn external_autoscan(
    State(state): State<AppState>,
    Query(q): Query<AutoscanQuery>,
    body: Option<Json<AutoscanBody>>,
) -> ApiResult<Value> {
    let b = body.map(|Json(v)| v).unwrap_or_default();
    let raw_path = b
        .path
        .or(q.path)
        .or(q.dir)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ApiError::bad_request("Provide 'path' or 'dir' in JSON body or query string")
        })?;
    let library_id_opt = b.library_id.or(q.library_id);
    let fresh = b.fresh.or(q.fresh).unwrap_or(false);

    let target = PathBuf::from(&raw_path);
    let library_id =
        resolve_library_for_path(&state, &target, library_id_opt.as_deref()).await?;
    let (res, paths) = state
        .watchers
        .scan_specific_path(&library_id, &target, fresh)
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?;

    Ok(Json(json!({
        "ok": true,
        "libraryId": library_id,
        "target": raw_path,
        "scanned": res.scanned,
        "added": res.added,
        "updated": res.updated,
        "removed": res.removed,
        "errors": res.errors,
        "paths": paths,
    })))
}

/// Flat live status summary directly usable by Heimdall Enhanced App, Homer Service widgets,
/// Homepage, and external dashboards without a proxy.
pub async fn external_widget_status(State(state): State<AppState>) -> ApiResult<Value> {
    let uptime_secs = state.started_at.elapsed().as_secs();
    let summary = state
        .db
        .dashboard_summary(&state.version, uptime_secs)
        .await?;
    let size_diff_gb = (summary.space_saved_bytes as f64) / (1024.0 * 1024.0 * 1024.0);
    let queued = summary.queued_transcode + summary.processing;
    let processed = summary.completed + summary.skipped;

    Ok(Json(json!({
        "status": "good",
        "ok": true,
        "service": "helm",
        "version": state.version,
        "uptimeSecs": uptime_secs,
        "uptime": uptime_secs,
        "os": std::env::consts::OS,
        // Helm native metrics
        "activeJobs": summary.active_jobs.len(),
        "nodesOnline": summary.online_nodes,
        "totalFiles": summary.total_files,
        "queuedFiles": summary.queued_transcode,
        "processingFiles": summary.processing,
        "completedFiles": summary.completed,
        "skippedFiles": summary.skipped,
        "errorFiles": summary.transcode_errors,
        "stagedFiles": summary.staged,
        "spaceSavedBytes": summary.space_saved_bytes,
        // Heimdall / Homer compatible widget fields
        "table1Count": queued,
        "table2Count": processed,
        "table3Count": summary.transcode_errors,
        "table4Count": summary.healthy,
        "table5Count": summary.health_errors,
        "table6Count": summary.staged,
        "queueCount": queued,
        "processedCount": processed,
        "erroredCount": summary.transcode_errors,
        "totalTranscodeCount": summary.completed,
        "sizeDiff": format!("{size_diff_gb:.2} GB"),
        "sizeDiffGb": (size_diff_gb * 100.0).round() / 100.0,
    })))
}

/// Liveness compatibility handler (`POST /api/v2/is-server-alive`).
pub async fn is_server_alive(State(state): State<AppState>) -> ApiResult<Value> {
    Ok(Json(json!({
        "status": "good",
        "alive": true,
        "version": state.version,
        "uptimeSecs": state.started_at.elapsed().as_secs(),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn spawn_disposable_server() -> (
        String,
        AppState,
        tempfile::TempDir,
        tokio::task::JoinHandle<()>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let db = helm_db::Database::connect(&dir.path().join("helm.db"))
            .await
            .unwrap();
        let (events_tx, _) = tokio::sync::broadcast::channel(128);
        let workers = helm_worker::WorkerManager::new(
            db.clone(),
            events_tx.clone(),
            dir.path().to_path_buf(),
            "0.1.0-test".into(),
        )
        .await
        .unwrap();
        let wake = workers.clone();
        let watchers = crate::scanner::FolderWatchManager::new(
            db.clone(),
            events_tx.clone(),
            Arc::new(move || wake.notify_work()),
            workers.clone(),
        );
        let state = AppState {
            runtime: crate::runtime::RuntimeContext::for_tests(dir.path()),
            db,
            workers,
            watchers,
            events: events_tx,
            data_dir: dir.path().to_path_buf(),
            web_dir: None,
            started_at: std::time::Instant::now(),
            version: "0.1.0-test".into(),
            login_limiter: crate::auth::LoginRateLimiter::default(),
            backups: crate::BackupCoordinator::default(),
            oidc_states: crate::oidc::OidcStateStore::default(),
            auth_runtime: crate::auth::AuthRuntime::default(),
        };
        let app = crate::build_router(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), state, dir, task)
    }

    #[tokio::test]
    async fn external_inform_autoscan_widget_status_and_discord_rules() {
        let (base, state, dir, task) = spawn_disposable_server().await;
        let client = reqwest::Client::new();

        // 1. Create a library with two subdirectories containing real tiny FFmpeg clips
        let media_root = dir.path().join("media");
        let sub_a = media_root.join("dir_a");
        let sub_b = media_root.join("dir_b");
        let cache = dir.path().join("cache");
        std::fs::create_dir_all(&sub_a).unwrap();
        std::fs::create_dir_all(&sub_b).unwrap();
        std::fs::create_dir_all(&cache).unwrap();

        let clip_a = sub_a.join("alpha.mkv");
        let clip_b = sub_b.join("beta.mkv");
        for clip in [&clip_a, &clip_b] {
            let st = tokio::process::Command::new("ffmpeg")
                .args([
                    "-y",
                    "-f",
                    "lavfi",
                    "-i",
                    "color=c=blue:s=160x90:d=1",
                    "-c:v",
                    "libx264",
                    "-pix_fmt",
                    "yuv420p",
                ])
                .arg(clip)
                .output()
                .await
                .unwrap();
            assert!(st.status.success(), "ffmpeg clip generation failed");
        }

        let lib: Value = client
            .post(format!("{base}/api/v1/libraries"))
            .json(&json!({
                "name": "External Lib",
                "sourcePaths": [media_root.to_string_lossy()],
                "cacheDir": cache.to_string_lossy(),
                "folderWatch": false,
                "scanOnStart": false,
                "paused": true
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let lib_id = lib["id"].as_str().unwrap().to_string();

        // Reject escapes even when the caller supplies a valid library ID.
        let outside = dir.path().join("outside.mkv");
        std::fs::copy(&clip_a, &outside).unwrap();
        assert!(state.watchers.scan_specific_path(
            &lib_id, &media_root.join("../outside.mkv"), false
        ).await.is_err());
        #[cfg(unix)]
        {
            let shortcut = sub_a.join("shortcut.mkv");
            std::os::unix::fs::symlink(&outside, &shortcut).unwrap();
            assert!(state.watchers.scan_specific_path(&lib_id, &shortcut, false).await.is_err());
        }

        // 2. external/autoscan scans ONLY dir_a (beta.mkv in dir_b must NOT be indexed)
        let auto_res: Value = client
            .post(format!("{base}/api/v1/external/autoscan"))
            .json(&json!({ "path": sub_a.to_string_lossy() }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(auto_res["ok"], true);
        assert_eq!(auto_res["added"], 1);
        let files_after_auto = state
            .db
            .list_files(helm_db::FileQuery {
                library_id: Some(lib_id.clone()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(files_after_auto.total, 1);
        assert_eq!(files_after_auto.items[0].file_name, "alpha.mkv");

        // 3. external/inform handles add, change, and delete convergence
        let inf_add: Value = client
            .post(format!("{base}/api/v1/external/inform"))
            .json(&json!({ "event": "add", "path": clip_b.to_string_lossy() }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(inf_add["added"], 1);
        assert_eq!(
            state
                .db
                .list_files(helm_db::FileQuery {
                    library_id: Some(lib_id.clone()),
                    ..Default::default()
                })
                .await
                .unwrap()
                .total,
            2
        );

        let inf_del: Value = client
            .post(format!("{base}/api/v1/external/inform"))
            .json(&json!({ "event": "delete", "path": clip_a.to_string_lossy() }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(inf_del["removed"], 1);
        let remaining = state
            .db
            .list_files(helm_db::FileQuery {
                library_id: Some(lib_id.clone()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(remaining.total, 1);
        assert_eq!(remaining.items[0].file_name, "beta.mkv");

        // 4. Widget status endpoints (/api/v1/external/status, /api/v2/status, /api/v2/is-server-alive)
        let st_v1: Value = client
            .get(format!("{base}/api/v1/external/status"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(st_v1["status"], "good");
        assert_eq!(st_v1["totalFiles"], 1);
        assert!(st_v1.get("table1Count").is_some());

        let st_v2: Value = client
            .get(format!("{base}/api/v2/status"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(st_v2["status"], "good");
        assert_eq!(st_v2["version"], "0.1.0-test");

        let alive: Value = client
            .post(format!("{base}/api/v2/is-server-alive"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(alive["alive"], true);

        // 5. Discord notification rules: enabled event delivers with customText; unsubscribed event delivers 0
        let sink_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let sink_addr = sink_listener.local_addr().unwrap();
        let received = Arc::new(Mutex::new(Vec::<Value>::new()));
        let rec_srv = received.clone();
        let sink_task = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = sink_listener.accept().await else {
                    break;
                };
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = Some(pos + 4);
                            let hdr = String::from_utf8_lossy(&raw[..pos]);
                            for line in hdr.lines() {
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.eq_ignore_ascii_case("content-length") {
                                        content_len = v.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(end) = header_end {
                        if raw.len() >= end + content_len {
                            break;
                        }
                    }
                }
                let end = header_end.unwrap_or(raw.len());
                if let Ok(v) = serde_json::from_slice::<Value>(&raw[end..]) {
                    rec_srv.lock().unwrap().push(v);
                }
                let _ = sock
                    .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                    .await;
            }
        });

        let put_disc: Value = client
            .put(format!("{base}/api/v1/notifications/discord"))
            .json(&json!({
                "webhookUrl": format!("http://{sink_addr}/api/webhooks/111/secret-tok"),
                "customText": "Deployment: homelab-primary\nRack: B2",
                "events": ["on_transcode_success", "on_transcode_cancelled", "on_staged", "on_update_ready"]
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(put_disc["enabled"], true);
        assert!(put_disc["urlMasked"].as_str().unwrap().contains("•••"));

        // Subscribed event -> 1 delivery
        let t_ok: Value = client
            .post(format!("{base}/api/v1/notifications/test"))
            .json(&json!({ "event": "on_transcode_cancelled" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(t_ok["delivered"], 1);

        // Unsubscribed event -> 0 deliveries
        let t_skip: Value = client
            .post(format!("{base}/api/v1/notifications/test"))
            .json(&json!({ "event": "on_cache_full" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(t_skip["delivered"], 0);
        assert_eq!(t_skip["skipped"], 1);

        let msgs = received.lock().unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0]["content"], "Deployment: homelab-primary\nRack: B2");

        sink_task.abort();
        task.abort();
    }
}
