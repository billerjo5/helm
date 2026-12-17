use helm_core::{
    default_container_filter, default_schedule, CreateLibraryRequest, HealthCheckMode,
    HealthCheckPolicy, HealthHwBackend, NodeCapabilities, NodeHealthCheckConfig, NodeMetrics,
    NodeRecord, QuickHealthEngine, StagingExpireAction, StorageMode, TranscodeProfile,
    UpdateLibraryRequest, UpdateNodeRequest, WorkerLimits,
};
use helm_db::Database;
use tempfile::TempDir;

#[tokio::test]
async fn persists_library_health_policy_and_node_health_config_and_revisions() {
    let dir = TempDir::new().unwrap();
    let db = Database::connect(&dir.path().join("health_policy.db"))
        .await
        .unwrap();

    let policy = HealthCheckPolicy {
        enabled: true,
        quick_enabled: true,
        thorough_enabled: true,
        quick_engine: QuickHealthEngine::Handbrake,
        allow_cpu_workers: true,
        allow_gpu_workers: true,
        gpu_fallback_to_cpu: false,
    };

    let created = db
        .create_library(CreateLibraryRequest {
            name: "Health Policy Lib".into(),
            source_paths: vec![dir.path().to_string_lossy().into_owned()],
            cache_dir: dir.path().join("cache").to_string_lossy().into_owned(),
            output_dir: None,
            container_filter: default_container_filter(),
            exclude_patterns: vec![],
            folder_watch: false,
            scan_interval_secs: 0,
            intake_delay_secs: 0,
            skip_hardlinks: false,
            scan_on_start: false,
            scanner_threads: 4,
            paused: false,
            staging_mode: true,
            max_staged_files: 0,
            min_cache_free_mib: 0,
            staging_auto_expire_hours: 0,
            staging_expire_action: StagingExpireAction::Reject,
            quarantine_dir: None,
            auto_quarantine_corrupted: false,
            schedule: default_schedule(),
            health_check_mode: HealthCheckMode::Quick,
            health_check_gpu: false,
            health_check_policy: Some(policy.clone()),
            transcode_profile: TranscodeProfile::default(),
            flow_id: None,
            priority: 0,
            queue_order: None,
            required_node_tags: vec![],
            variables: Default::default(),
        })
        .await
        .unwrap();

    assert_eq!(created.health_check_mode, HealthCheckMode::Both);
    assert!(created.health_check_gpu);
    assert_eq!(created.effective_health_policy(), policy);

    let reloaded = db.get_library(&created.id).await.unwrap().unwrap();
    assert_eq!(reloaded.effective_health_policy(), policy);

    // Update policy and verify revision history captures & restores it
    let updated_policy = HealthCheckPolicy {
        enabled: true,
        quick_enabled: false,
        thorough_enabled: true,
        quick_engine: QuickHealthEngine::Ffprobe,
        allow_cpu_workers: false,
        allow_gpu_workers: true,
        gpu_fallback_to_cpu: true,
    };
    let updated = db
        .update_library(
            &created.id,
            UpdateLibraryRequest {
                health_check_policy: Some(updated_policy.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated.health_check_mode, HealthCheckMode::Thorough);
    assert!(updated.health_check_gpu);
    assert_eq!(updated.effective_health_policy(), updated_policy);

    let restored = db
        .restore_library_snapshot(&created.id, &created, 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(restored.effective_health_policy(), policy);

    // Per-node health check config persistence
    let node = NodeRecord {
        id: "node-health-1".into(),
        name: "Health Node".into(),
        is_embedded: false,
        status: "online".into(),
        os: "linux".into(),
        arch: "x86_64".into(),
        version: "0.1.0".into(),
        storage_mode: StorageMode::Direct,
        capabilities: NodeCapabilities::default(),
        worker_limits: WorkerLimits::default(),
        health_check_config: NodeHealthCheckConfig::default(),
        path_mappings: vec![],
        allowed_library_ids: vec![],
        tags: vec![],
        paused: false,
        schedule: default_schedule(),
        priority: 10,
        last_seen_at: "2026-01-01T00:00:00Z".into(),
        metrics: NodeMetrics::default(),
    };
    db.upsert_node(&node).await.unwrap();

    let cfg = NodeHealthCheckConfig {
        cpu_input_args: vec!["-err_detect".into(), "aggressive".into()],
        cpu_output_args: vec!["-map".into(), "0:v:0".into()],
        gpu_input_args: vec!["-extra_hw_frames".into(), "4".into()],
        gpu_output_args: vec!["-an".into()],
        vaapi_device: Some("/dev/dri/renderD129".into()),
        hwaccel_backend: HealthHwBackend::Vaapi,
    };
    let saved_node = db
        .update_node(
            &node.id,
            UpdateNodeRequest {
                health_check_config: Some(cfg.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved_node.health_check_config, cfg);

    // Re-upserting node on reconnect preserves user-configured health_check_config
    db.upsert_node(&node).await.unwrap();
    let after_reconnect = db.get_node(&node.id).await.unwrap().unwrap();
    assert_eq!(after_reconnect.health_check_config, cfg);
}
