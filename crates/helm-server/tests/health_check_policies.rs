use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use helm_core::{
    HealthCheckMode, HealthStatus, Job, JobType, Library, LiveEvent, NodeRecord, QuickHealthEngine,
    RoutingWaitingReason,
};
use helm_db::{Database, UpsertScannedFile};
use helm_server::{
    auth, build_router, oidc, scanner::FolderWatchManager, AppState, BackupCoordinator,
};
use helm_worker::{WorkerManager, EMBEDDED_NODE_ID};
use serde_json::json;
use tempfile::TempDir;
use tokio::sync::broadcast;

fn generate_h264_mp4(path: &Path) {
    let status = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=duration=2:size=320x240:rate=24",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-movflags",
            "+faststart",
        ])
        .arg(path)
        .status()
        .expect("ffmpeg should be available");
    assert!(status.success(), "failed to generate {}", path.display());
}

fn write_corrupt_tail(src: &Path, dst: &Path) {
    let mut bytes = std::fs::read(src).unwrap();
    let start = ((bytes.len() as f64) * 0.75) as usize;
    let end = bytes.len().saturating_sub(8);
    for b in &mut bytes[start..end] {
        *b ^= 0xAA;
    }
    std::fs::write(dst, bytes).unwrap();
}

async fn spin_up_test_server(
    tmp: &TempDir,
) -> (
    Database,
    WorkerManager,
    String,
    reqwest::Client,
    tokio::task::JoinHandle<()>,
) {
    let db = Database::connect(&tmp.path().join("helm.db"))
        .await
        .unwrap();
    let (events_tx, _) = broadcast::channel::<LiveEvent>(256);
    let workers = WorkerManager::new(
        db.clone(),
        events_tx.clone(),
        tmp.path().to_path_buf(),
        "test".into(),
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
        auth_runtime: Default::default(),
        runtime: helm_server::runtime::RuntimeContext::for_tests(tmp.path()),
        db: db.clone(),
        workers: workers.clone(),
        watchers,
        events: events_tx,
        web_dir: None,
        data_dir: tmp.path().to_path_buf(),
        version: "test".into(),
        started_at: Instant::now(),
        login_limiter: auth::LoginRateLimiter::default(),
        backups: BackupCoordinator::default(),
        oidc_states: oidc::OidcStateStore::default(),
    };
    let app = build_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (
        db,
        workers,
        format!("http://{addr}"),
        reqwest::Client::new(),
        server_task,
    )
}

async fn wait_for_health_status(
    db: &Database,
    file_id: &str,
    expected: HealthStatus,
) -> helm_core::MediaFile {
    for _ in 0..80 {
        if let Some(f) = db.get_file(file_id).await.unwrap() {
            if f.health_status == expected {
                return f;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let current = db.get_file(file_id).await.unwrap();
    panic!("timed out waiting for health status {expected:?}, got {current:?}");
}

#[tokio::test]
async fn health_policy_validation_modes_worker_eligibility_and_per_node_options() {
    let tmp = TempDir::new().unwrap();
    let media_dir = tmp.path().join("media");
    let cache_dir = tmp.path().join("cache");
    std::fs::create_dir_all(&media_dir).unwrap();
    std::fs::create_dir_all(&cache_dir).unwrap();

    let clean_clip = media_dir.join("clean.mp4");
    let corrupt_tail_clip = media_dir.join("corrupt_tail.mp4");
    let cpu_opts_clip = media_dir.join("cpu_opts.mp4");
    let dual_pool_clip = media_dir.join("dual_pool.mp4");
    let gpu_only_clip = media_dir.join("gpu_only.mp4");
    generate_h264_mp4(&clean_clip);
    write_corrupt_tail(&clean_clip, &corrupt_tail_clip);
    std::fs::copy(&clean_clip, &cpu_opts_clip).unwrap();
    std::fs::copy(&clean_clip, &dual_pool_clip).unwrap();
    std::fs::copy(&clean_clip, &gpu_only_clip).unwrap();

    let (db, workers, base, client, server_task) = spin_up_test_server(&tmp).await;

    // 1. Reject enabling health checks with neither quick nor thorough selected
    let bad_resp = client
        .post(format!("{base}/api/v1/libraries"))
        .json(&json!({
            "name": "Invalid Empty Selection",
            "sourcePaths": [media_dir.to_string_lossy()],
            "cacheDir": cache_dir.to_string_lossy(),
            "healthCheckPolicy": {
                "enabled": true,
                "quickEnabled": false,
                "thoroughEnabled": false,
                "quickEngine": "ffprobe",
                "allowCpuWorkers": true,
                "allowGpuWorkers": false,
                "gpuFallbackToCpu": true
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_resp.status(), reqwest::StatusCode::BAD_REQUEST);

    // Accept Both enabled + HandBrake quick engine independent of FFmpeg transcode engine
    let both_hb_lib: Library = client
        .post(format!("{base}/api/v1/libraries"))
        .json(&json!({
            "name": "Both + HandBrake Quick",
            "sourcePaths": [media_dir.to_string_lossy()],
            "cacheDir": cache_dir.to_string_lossy(),
            "healthCheckPolicy": {
                "enabled": true,
                "quickEnabled": true,
                "thoroughEnabled": true,
                "quickEngine": "handbrake",
                "allowCpuWorkers": true,
                "allowGpuWorkers": false,
                "gpuFallbackToCpu": true
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(both_hb_lib.health_check_mode, HealthCheckMode::Both);
    assert_eq!(
        both_hb_lib.effective_health_policy().quick_engine,
        QuickHealthEngine::Handbrake
    );

    // If HandBrakeCLI is absent locally, verify waiting-reasons explains the missing tool
    let caps = workers.capabilities().await;
    if caps.handbrake_version.is_none() {
        let hb_file = media_dir.join("hb_wait.mp4");
        std::fs::copy(&clean_clip, &hb_file).unwrap();
        let meta = std::fs::metadata(&hb_file).unwrap();
        db.upsert_scanned_file(UpsertScannedFile {
            library_id: both_hb_lib.id.clone(),
            abs_path: hb_file.to_string_lossy().into_owned(),
            relative_path: "hb_wait.mp4".into(),
            file_name: "hb_wait.mp4".into(),
            extension: "mp4".into(),
            size_bytes: meta.len() as i64,
            mtime_ms: 1000,
            initial_status: helm_core::FileStatus::Skipped,
            initial_health_status: HealthStatus::Queued,
            container: Some("mp4".into()),
            video_codec: Some("h264".into()),
            video_width: Some(320),
            video_height: Some(240),
            video_bit_depth: Some(8),
            hdr_format: None,
            audio_codecs: vec![],
            subtitle_codecs: vec![],
            duration_secs: Some(2.0),
            bitrate_bps: Some(500_000),
            probe_json: None,
        })
        .await
        .unwrap();

        let reasons: Vec<RoutingWaitingReason> = client
            .get(format!("{base}/api/v1/system/waiting-reasons"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(
            reasons
                .iter()
                .any(|r| r.kind == "health_tools" && r.scope_id == both_hb_lib.id),
            "expected health_tools waiting reason for missing HandBrakeCLI, got {reasons:?}"
        );
    }

    // 2. Validate and save per-node healthCheckConfig (reject invalid, persist valid)
    let bad_node_resp = client
        .patch(format!("{base}/api/v1/nodes/{EMBEDDED_NODE_ID}"))
        .json(&json!({
            "healthCheckConfig": {
                "vaapiDevice": "/dev/dri/../etc/passwd"
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_node_resp.status(), reqwest::StatusCode::BAD_REQUEST);

    let updated_node: NodeRecord = client
        .patch(format!("{base}/api/v1/nodes/{EMBEDDED_NODE_ID}"))
        .json(&json!({
            "workerLimits": { "healthCheck": 2, "healthCheckGpu": 0 },
            "healthCheckConfig": {
                "cpuInputArgs": ["-err_detect", "aggressive"],
                "cpuOutputArgs": ["-map", "0:v:0"],
                "gpuInputArgs": ["-extra_hw_frames", "4"],
                "gpuOutputArgs": ["-an"],
                "vaapiDevice": "/dev/dri/renderD128",
                "hwaccelBackend": "auto"
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        updated_node.health_check_config.cpu_input_args,
        vec!["-err_detect", "aggressive"]
    );
    assert_eq!(
        updated_node.health_check_config.cpu_output_args,
        vec!["-map", "0:v:0"]
    );
    assert_eq!(
        updated_node.health_check_config.gpu_input_args,
        vec!["-extra_hw_frames", "4"]
    );
    assert_eq!(
        updated_node.health_check_config.gpu_output_args,
        vec!["-an"]
    );

    // 3. Separate quick & thorough libraries, dual CPU+GPU worker eligibility, and CPU fallback admission:
    //    - Quick library vs Thorough CPU+GPU library (with healthCheckGpu=0, CPU+GPU library still admits on CPU!)
    let quick_lib: Library = client
        .post(format!("{base}/api/v1/libraries"))
        .json(&json!({
            "name": "Quick Lib",
            "sourcePaths": [media_dir.to_string_lossy()],
            "cacheDir": cache_dir.to_string_lossy(),
            "healthCheckPolicy": {
                "enabled": true,
                "quickEnabled": true,
                "thoroughEnabled": false,
                "quickEngine": "ffprobe",
                "allowCpuWorkers": true,
                "allowGpuWorkers": false,
                "gpuFallbackToCpu": true
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let dual_pool_lib: Library = client
        .post(format!("{base}/api/v1/libraries"))
        .json(&json!({
            "name": "Dual CPU+GPU Thorough Lib",
            "sourcePaths": [media_dir.to_string_lossy()],
            "cacheDir": cache_dir.to_string_lossy(),
            "healthCheckPolicy": {
                "enabled": true,
                "quickEnabled": false,
                "thoroughEnabled": true,
                "quickEngine": "ffprobe",
                "allowCpuWorkers": true,
                "allowGpuWorkers": true,
                "gpuFallbackToCpu": true
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let gpu_only_lib: Library = client
        .post(format!("{base}/api/v1/libraries"))
        .json(&json!({
            "name": "GPU-Only Thorough Lib",
            "sourcePaths": [media_dir.to_string_lossy()],
            "cacheDir": cache_dir.to_string_lossy(),
            "healthCheckPolicy": {
                "enabled": true,
                "quickEnabled": false,
                "thoroughEnabled": true,
                "quickEngine": "ffprobe",
                "allowCpuWorkers": false,
                "allowGpuWorkers": true,
                "gpuFallbackToCpu": false
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let insert_clip = |lib_id: String, path: &Path, name: &str| {
        let db = db.clone();
        let abs = path.to_string_lossy().into_owned();
        let size = std::fs::metadata(path).unwrap().len() as i64;
        let name = name.to_string();
        async move {
            db.upsert_scanned_file(UpsertScannedFile {
                library_id: lib_id,
                abs_path: abs,
                relative_path: name.clone(),
                file_name: name,
                extension: "mp4".into(),
                size_bytes: size,
                mtime_ms: 1000,
                initial_status: helm_core::FileStatus::Skipped,
                initial_health_status: HealthStatus::Queued,
                container: Some("mp4".into()),
                video_codec: Some("h264".into()),
                video_width: Some(320),
                video_height: Some(240),
                video_bit_depth: Some(8),
                hdr_format: None,
                audio_codecs: vec![],
                subtitle_codecs: vec![],
                duration_secs: Some(2.0),
                bitrate_bps: Some(500_000),
                probe_json: None,
            })
            .await
            .unwrap()
            .0
        }
    };

    let f_quick = insert_clip(quick_lib.id.clone(), &clean_clip, "clean.mp4").await;
    let f_corrupt = insert_clip(
        dual_pool_lib.id.clone(),
        &corrupt_tail_clip,
        "corrupt_tail.mp4",
    )
    .await;
    let f_cpu_opts = insert_clip(dual_pool_lib.id.clone(), &cpu_opts_clip, "cpu_opts.mp4").await;
    let f_gpu_only = insert_clip(gpu_only_lib.id.clone(), &gpu_only_clip, "gpu_only.mp4").await;

    workers.start_background_loops();
    workers.notify_work();

    // Quick lib passes clean clip
    wait_for_health_status(&db, &f_quick.id, HealthStatus::Healthy).await;
    // Dual CPU+GPU lib admits via CPU even though healthCheckGpu==0, passes clean & catches corrupt-tail!
    wait_for_health_status(&db, &f_cpu_opts.id, HealthStatus::Healthy).await;
    wait_for_health_status(&db, &f_corrupt.id, HealthStatus::Corrupted).await;

    // Verify per-node CPU input/output options appeared in the CPU thorough job command, NOT GPU options
    let jobs: Vec<Job> = db.list_jobs(50, None, None).await.unwrap();
    let cpu_job = jobs
        .iter()
        .find(|j| j.file_id == f_cpu_opts.id && j.job_type == JobType::HealthCheck)
        .expect("CPU thorough health job should exist");
    assert_eq!(cpu_job.worker_slot, "health");
    let preview = cpu_job.command_preview.as_deref().unwrap_or("");
    assert!(
        preview.contains("-err_detect aggressive"),
        "missing CPU input args in preview: {preview}"
    );
    assert!(
        preview.contains("-map 0:v:0"),
        "missing CPU output args in preview: {preview}"
    );
    assert!(
        !preview.contains("-extra_hw_frames"),
        "GPU input args leaked into CPU job: {preview}"
    );

    // GPU-only library MUST still be Queued while healthCheckGpu == 0 and report gpu_health waiting reason
    let still_waiting = db.get_file(&f_gpu_only.id).await.unwrap().unwrap();
    assert_eq!(still_waiting.health_status, HealthStatus::Queued);
    let reasons: Vec<RoutingWaitingReason> = client
        .get(format!("{base}/api/v1/system/waiting-reasons"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        reasons
            .iter()
            .any(|r| r.kind == "gpu_health" && r.scope_id == gpu_only_lib.id),
        "expected gpu_health waiting reason when healthCheckGpu=0, got {reasons:?}"
    );

    // If this host has a detected hardware decoder (e.g. local NVIDIA CUDA), enable 1 GPU slot and
    // verify GPU-only admission and GPU input/output options!
    if helm_media::select_hwaccel_for_health_decode(&caps).is_some() {
        client
            .patch(format!("{base}/api/v1/nodes/{EMBEDDED_NODE_ID}"))
            .json(&json!({
                "workerLimits": { "healthCheck": 0, "healthCheckGpu": 1 }
            }))
            .send()
            .await
            .unwrap();

        wait_for_health_status(&db, &f_gpu_only.id, HealthStatus::Healthy).await;

        let jobs2: Vec<Job> = db.list_jobs(50, None, None).await.unwrap();
        let gpu_job = jobs2
            .iter()
            .find(|j| j.file_id == f_gpu_only.id && j.job_type == JobType::HealthCheck)
            .expect("GPU thorough health job should exist");
        assert_eq!(gpu_job.worker_slot, "health_gpu");
        let gpu_preview = gpu_job.command_preview.as_deref().unwrap_or("");
        assert!(
            gpu_preview.contains("-extra_hw_frames 4"),
            "missing GPU input args: {gpu_preview}"
        );
        assert!(
            gpu_preview.contains("-an"),
            "missing GPU output args: {gpu_preview}"
        );
        assert!(
            !gpu_preview.contains("-err_detect"),
            "CPU input args leaked into GPU job: {gpu_preview}"
        );
        assert!(
            !gpu_preview.contains("-map 0:v:0"),
            "CPU output args leaked into GPU job: {gpu_preview}"
        );

        // Dual CPU+GPU library also runs on GPU slot when GPU slot is open!
        let f_dual_gpu =
            insert_clip(dual_pool_lib.id.clone(), &dual_pool_clip, "dual_pool.mp4").await;
        workers.notify_work();
        wait_for_health_status(&db, &f_dual_gpu.id, HealthStatus::Healthy).await;
        let jobs3: Vec<Job> = db.list_jobs(50, None, None).await.unwrap();
        let dual_gpu_job = jobs3
            .iter()
            .find(|j| j.file_id == f_dual_gpu.id && j.job_type == JobType::HealthCheck)
            .expect("Dual library GPU health job should exist");
        assert_eq!(dual_gpu_job.worker_slot, "health_gpu");
    }

    server_task.abort();
}
