use axum::extract::{Path as AxumPath, State};
use axum::Json;
use helm_db::LibraryStatusSummary;

use crate::{ApiError, ApiResult, AppState};

pub(super) async fn get_library_status(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<LibraryStatusSummary> {
    let summary = state
        .db
        .library_status(&id)
        .await?
        .ok_or_else(|| ApiError::not_found("Library not found"))?;
    Ok(Json(summary))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use axum::http::StatusCode;
    use helm_core::{
        CreateLibraryRequest, FileStatus, HealthStatus, Job, JobStatus, JobType, LiveEvent,
        MediaEngine,
    };
    use helm_db::{Database, LibraryStatusSummary, UpsertScannedFile};
    use helm_worker::WorkerManager;
    use serde_json::json;
    use tempfile::TempDir;
    use tokio::sync::broadcast;

    use crate::{
        auth, build_router, oidc, scanner::FolderWatchManager, AppState, BackupCoordinator,
    };

    #[tokio::test]
    async fn library_status_reports_per_library_backlog_and_health_counts() {
        let dir = TempDir::new().unwrap();
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let db = Database::connect(&data_dir.join("helm.db")).await.unwrap();

        let (events_tx, _) = broadcast::channel::<LiveEvent>(64);
        let workers = WorkerManager::new(
            db.clone(),
            events_tx.clone(),
            data_dir.clone(),
            "test-lib-status".into(),
        )
        .await
        .unwrap();
        let watchers = FolderWatchManager::new(
            db.clone(),
            events_tx.clone(),
            Arc::new(|| {}),
            workers.clone(),
        );
        let state = AppState {
            db: db.clone(),
            workers,
            watchers,
            events: events_tx,
            runtime: crate::runtime::RuntimeContext::for_tests(&data_dir),
            data_dir,
            web_dir: None,
            started_at: Instant::now(),
            version: "test-lib-status".into(),
            login_limiter: auth::LoginRateLimiter::default(),
            backups: BackupCoordinator::default(),
            oidc_states: oidc::OidcStateStore::default(),
            auth_runtime: crate::auth::AuthRuntime::default(),
        };
        let app = build_router(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}/api/v1");
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let src_a = dir.path().join("lib-a");
        let src_b = dir.path().join("lib-b");
        let cache = dir.path().join("cache");
        std::fs::create_dir_all(&src_a).unwrap();
        std::fs::create_dir_all(&src_b).unwrap();
        std::fs::create_dir_all(&cache).unwrap();

        let lib_a = db
            .create_library(
                serde_json::from_value::<CreateLibraryRequest>(json!({
                    "name": "Movies",
                    "sourcePaths": [src_a],
                    "cacheDir": cache,
                    "folderWatch": false,
                    "paused": true,
                    "priority": 15
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        let lib_b = db
            .create_library(
                serde_json::from_value::<CreateLibraryRequest>(json!({
                    "name": "Shows",
                    "sourcePaths": [src_b],
                    "cacheDir": cache,
                    "folderWatch": false,
                    "paused": false,
                    "priority": 0
                }))
                .unwrap(),
            )
            .await
            .unwrap();

        let insert_file =
            |lib_id: String, name: &str, status: FileStatus, health: HealthStatus, size: i64| {
                let db = db.clone();
                let path = src_a.join(name);
                let name = name.to_string();
                async move {
                    db.upsert_scanned_file(UpsertScannedFile {
                        library_id: lib_id,
                        abs_path: path.to_string_lossy().into_owned(),
                        relative_path: name.clone(),
                        file_name: name,
                        extension: "mkv".into(),
                        size_bytes: size,
                        mtime_ms: 1000,
                        initial_status: status,
                        initial_health_status: health,
                        container: Some("matroska".into()),
                        video_codec: Some("h264".into()),
                        video_width: Some(1920),
                        video_height: Some(1080),
                        video_bit_depth: Some(8),
                        hdr_format: None,
                        audio_codecs: vec!["aac".into()],
                        subtitle_codecs: vec![],
                        duration_secs: Some(60.0),
                        bitrate_bps: Some(1000),
                        probe_json: None,
                    })
                    .await
                    .unwrap()
                    .0
                }
            };

        let f_proc = insert_file(
            lib_a.id.clone(),
            "a1.mkv",
            FileStatus::Processing,
            HealthStatus::Healthy,
            500,
        )
        .await;
        insert_file(
            lib_a.id.clone(),
            "a2.mkv",
            FileStatus::Queued,
            HealthStatus::Queued,
            1000,
        )
        .await;
        insert_file(
            lib_a.id.clone(),
            "a3.mkv",
            FileStatus::Error,
            HealthStatus::Corrupted,
            2000,
        )
        .await;
        insert_file(
            lib_b.id.clone(),
            "b1.mkv",
            FileStatus::Completed,
            HealthStatus::Healthy,
            4000,
        )
        .await;

        db.insert_job(&Job {
            id: "job-a-running".into(),
            file_id: f_proc.id,
            library_id: lib_a.id.clone(),
            file_name: "a1.mkv".into(),
            job_type: JobType::Transcode,
            engine: MediaEngine::Ffmpeg,
            node_id: "embedded".into(),
            worker_slot: "cpu-0".into(),
            status: JobStatus::Running,
            priority: 0,
            progress_pct: 40.0,
            fps: 30.0,
            speed: 1.5,
            eta_secs: Some(10.0),
            current_step: "Encoding".into(),
            input_size_bytes: 500,
            output_size_bytes: None,
            command_preview: None,
            started_at: "2026-12-17T10:00:00Z".into(),
            finished_at: None,
            report_path: None,
            error_summary: None,
            quality_metrics: None,
        })
        .await
        .unwrap();

        let client = reqwest::Client::new();
        let st_a: LibraryStatusSummary = client
            .get(format!("{base}/libraries/{}/status", lib_a.id))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(st_a.library_id, lib_a.id);
        assert_eq!(st_a.name, "Movies");
        assert!(st_a.paused);
        assert_eq!(st_a.priority, 15);
        assert_eq!(st_a.total_files, 3);
        assert_eq!(st_a.queued_transcode, 1);
        assert_eq!(st_a.processing, 1);
        assert_eq!(st_a.transcode_errors, 1);
        assert_eq!(st_a.healthy, 1);
        assert_eq!(st_a.health_queued, 1);
        assert_eq!(st_a.health_corrupted, 1);
        assert_eq!(st_a.health_errors, 1);
        assert_eq!(st_a.active_jobs, 1);
        assert_eq!(st_a.total_size_bytes, 3500);

        let st_b: LibraryStatusSummary = client
            .get(format!("{base}/libraries/{}/status", lib_b.id))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(st_b.total_files, 1);
        assert_eq!(st_b.completed, 1);
        assert_eq!(st_b.active_jobs, 0);

        let missing = client
            .get(format!("{base}/libraries/nonexistent/status"))
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);

        handle.abort();
    }
}
