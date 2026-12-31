mod tdarr;
pub mod auth;
mod automation_controls;
mod automation_notifications;
pub mod automations;
pub mod backup_status;
mod cache;
pub mod dashboards;
mod file_recovery;
pub mod help_console;
pub mod cron;
pub mod diagnostics;
pub mod external;
pub mod nodes_ws;
pub mod oidc;
pub mod openapi;
pub mod phase4_routes;
mod library_config;
pub mod library_maintenance;
mod node_controls;
mod library_status;
mod source_probe;
mod report_search;
mod plugin_stacks;
mod plugin_repository;
pub mod mcp;
pub mod sample;
pub mod scanner;
pub mod servers;
pub mod runtime;
pub mod system_ops;
pub mod updater;
pub mod onboarding;

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::middleware;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
use axum::{Json, Router};
use chrono::Utc;
use futures_util::stream::Stream;
use futures_util::FutureExt;
use helm_core::*;
use helm_db::{AdjustmentOutcome, Database, FileQuery};
use helm_flow::{
    builtin_blocks, curated_profile_presets, find_registry_plugin, referenced_plugin_slugs,
    referenced_sub_flow_ids, remap_sub_flow_ids, simulate_flow_with_variables,
    starter_flow_templates, validate_flow_graph, validate_flow_references,
};
use helm_worker::WorkerManager;
use serde::Deserialize;
use serde_json::json;
use tokio::fs;
use tokio::sync::broadcast;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt;
use tower_http::cors::CorsLayer;
use tower_http::trace::TraceLayer;
use tracing::{info, warn};
use uuid::Uuid;

use crate::automations::{execute_automation, spawn_automation_loops, validate_automation_request};
use crate::scanner::FolderWatchManager;

pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub ui_port: Option<u16>,
    pub base_path: String,
    pub home_dir: Option<PathBuf>,
    pub config_file: Option<PathBuf>,
    pub data_dir: PathBuf,
    pub logs_dir: Option<PathBuf>,
    pub cache_dir: Option<PathBuf>,
    pub updates_dir: Option<PathBuf>,
    pub web_dir: Option<PathBuf>,
    pub auth: auth::StartupAuthConfig,
    pub internal_worker: bool,
    pub in_container: bool,
    pub container_role: Option<String>,
    pub open_browser: bool,
    pub update_index_url: Option<String>,
    pub tools: ToolOverrides,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: "0.0.0.0".to_string(),
            port: 8484,
            ui_port: None,
            base_path: String::new(),
            home_dir: None,
            config_file: None,
            data_dir: PathBuf::from("./data"),
            logs_dir: None,
            cache_dir: None,
            updates_dir: None,
            web_dir: None,
            auth: auth::StartupAuthConfig::default(),
            internal_worker: true,
            in_container: false,
            container_role: None,
            open_browser: false,
            update_index_url: None,
            tools: ToolOverrides::default(),
        }
    }
}

#[derive(Clone, Default)]
pub struct BackupCoordinator {
    pub lock: Arc<tokio::sync::Mutex<()>>,
    pub wake: Arc<tokio::sync::Notify>,
    pub tracker: backup_status::BackupStatusTracker,
}

#[derive(Clone)]
pub struct AppState {
    pub db: Database,
    pub workers: WorkerManager,
    pub watchers: Arc<FolderWatchManager>,
    pub events: broadcast::Sender<LiveEvent>,
    pub data_dir: PathBuf,
    pub web_dir: Option<PathBuf>,
    pub started_at: Instant,
    pub version: String,
    pub login_limiter: auth::LoginRateLimiter,
    pub backups: BackupCoordinator,
    pub oidc_states: oidc::OidcStateStore,
    pub auth_runtime: auth::AuthRuntime,
    pub runtime: Arc<runtime::RuntimeContext>,
}

async fn seed_initial_starter_templates(db: &Database) -> Result<usize> {
    let already_seeded = db
        .get_setting("starter_templates_seeded")
        .await?
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if already_seeded {
        return Ok(0);
    }
    if !db.list_flows().await?.is_empty() {
        db.set_setting("starter_templates_seeded", &json!(true))
            .await?;
        return Ok(0);
    }
    let mut count = 0usize;
    for tpl in starter_flow_templates() {
        db.create_flow_with_options(
            tpl.request,
            Some(tpl.key.to_string()),
            "Seeded starter template",
        )
        .await?;
        count += 1;
    }
    db.set_setting("starter_templates_seeded", &json!(true))
        .await?;
    Ok(count)
}

pub async fn run_server(cfg: ServerConfig) -> Result<()> {
    let base_path = runtime::normalize_base_path(&cfg.base_path)?;
    helm_media::tools::set_tool_overrides(cfg.tools.clone());

    let home_dir = cfg.home_dir.clone().unwrap_or_else(|| cfg.data_dir.clone());
    let logs_dir = cfg
        .logs_dir
        .clone()
        .unwrap_or_else(|| home_dir.join("logs"));
    let cache_dir = cfg
        .cache_dir
        .clone()
        .unwrap_or_else(|| home_dir.join("cache"));
    let updates_dir = cfg
        .updates_dir
        .clone()
        .unwrap_or_else(|| home_dir.join("updates"));

    fs::create_dir_all(&cfg.data_dir).await?;
    fs::create_dir_all(&logs_dir).await?;
    fs::create_dir_all(&cache_dir).await?;
    fs::create_dir_all(&updates_dir).await?;

    let db_path = cfg.data_dir.join("helm.db");
    let db = Database::connect(&db_path).await?;
    let active_auth_secret = auth::apply_startup_auth_config(&db, &cfg.auth).await?;
    let (mcp_token_hash, mcp_env_locks) = auth::parse_startup_mcp_runtime(&cfg.auth)?;
    if mcp_token_hash.is_some() {
        info!("Configured independent startup MCP authentication token");
    }
    if mcp_env_locks.enabled.is_some() || mcp_env_locks.permissions.is_some() {
        info!(
            enabled_locked = mcp_env_locks.enabled.is_some(),
            permissions_locked = mcp_env_locks.permissions.is_some(),
            "Loaded environment-locked MCP policy"
        );
    }
    let env_sso_providers = oidc::load_env_sso_providers();
    if !env_sso_providers.is_empty() {
        let names: Vec<&str> = env_sso_providers.keys().map(String::as_str).collect();
        info!(providers = ?names, "Loaded environment-managed SSO provider configuration");
    }
    let recovered = db.recover_stale_processing().await?;
    if recovered > 0 {
        warn!(recovered, "Recovered interrupted jobs back to queued");
    }

    // Seed clean-room starter Flow templates once on brand-new installations; record the marker so
    // restarting after deleting all flows never silently re-adds deleted templates.
    if seed_initial_starter_templates(&db).await? > 0 {
        info!("Seeded built-in starter Flow templates");
    }

    let (events_tx, _) = broadcast::channel::<LiveEvent>(512);
    let version = std::env::var("HELM_VERSION_OVERRIDE")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());

    let workers = WorkerManager::new_with_options(
        db.clone(),
        events_tx.clone(),
        cfg.data_dir.clone(),
        version.clone(),
        cfg.internal_worker,
    )
    .await?;
    workers.start_background_loops();

    let wake_workers = workers.clone();
    let watchers = FolderWatchManager::new(
        db.clone(),
        events_tx.clone(),
        Arc::new(move || wake_workers.notify_work()),
        workers.clone(),
    );
    let _ = watchers.sync_watchers().await;

    let (restart_tx, restart_rx) = tokio::sync::watch::channel(None);
    let ui_port = cfg.ui_port.filter(|p| *p != cfg.port);
    let runtime_ctx = Arc::new(runtime::RuntimeContext {
        host: cfg.host.clone(),
        port: cfg.port,
        ui_port,
        base_path: base_path.clone(),
        home_dir,
        config_file: cfg.config_file.clone(),
        data_dir: cfg.data_dir.clone(),
        logs_dir,
        cache_dir,
        updates_dir,
        internal_worker: cfg.internal_worker,
        in_container: cfg.in_container,
        container_role: cfg.container_role.clone(),
        update_index_url: cfg.update_index_url.clone(),
        tools: cfg.tools.clone(),
        updater_lock: tokio::sync::Mutex::new(()),
        restart_tx,
        ui_restart_notify: Arc::new(tokio::sync::Notify::new()),
        ui_restart_count: Arc::new(std::sync::atomic::AtomicU64::new(0)),
    });

    let state = AppState {
        db,
        workers,
        watchers,
        events: events_tx,
        data_dir: cfg.data_dir.clone(),
        web_dir: cfg.web_dir.clone(),
        started_at: Instant::now(),
        version,
        login_limiter: auth::LoginRateLimiter::default(),
        backups: BackupCoordinator::default(),
        oidc_states: oidc::OidcStateStore::default(),
        auth_runtime: auth::AuthRuntime::with_startup(active_auth_secret, env_sso_providers)
            .with_startup_mcp(mcp_token_hash, mcp_env_locks),
        runtime: runtime_ctx.clone(),
    };

    updater::reconcile_state_on_startup(&state).await;

    spawn_automation_loops(state.clone());
    plugin_repository::start(state.clone());
    phase4_routes::spawn_integration_event_loop(state.clone());
    phase4_routes::spawn_backup_scheduler_loop(state.clone());

    // Emit server startup event shortly after boot so Startup notification rules receive it
    let start_events = state.events.clone();
    let start_ver = state.version.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let _ = start_events.send(LiveEvent::ServerStarted { version: start_ver });
    });

    let intake = state.watchers.clone();
    tokio::spawn(async move {
        loop {
            if let Err(err) = intake.process_intake().await {
                warn!(%err, "Intake sweep failed");
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });
    let startup = state.watchers.clone();
    let startup_libs = state.db.list_libraries().await?;
    tokio::spawn(async move {
        for lib in startup_libs
            .into_iter()
            .filter(|l| l.scan_on_start && !l.paused)
        {
            if let Err(err) = startup.scan_library(&lib.id, false).await {
                warn!(%err, library = %lib.name, "Startup scan failed");
            }
        }
    });

    // Periodic interval scanner loop
    let periodic_state = state.clone();
    tokio::spawn(async move {
        let mut last_scans: std::collections::HashMap<String, Instant> =
            std::collections::HashMap::new();
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            if let Ok(libs) = periodic_state.db.list_libraries().await {
                for lib in libs {
                    if lib.paused || lib.scan_interval_secs == 0 {
                        continue;
                    }
                    let due = last_scans
                        .get(&lib.id)
                        .map(|t| t.elapsed() >= Duration::from_secs(lib.scan_interval_secs))
                        .unwrap_or(false);
                    if due {
                        last_scans.insert(lib.id.clone(), Instant::now());
                        if let Ok(res) =
                            periodic_state.watchers.scan_library(&lib.id, false).await
                        {
                            if res.added > 0 || res.updated > 0 {
                                periodic_state.workers.notify_work();
                            }
                        }
                    } else {
                        last_scans.entry(lib.id.clone()).or_insert_with(Instant::now);
                    }
                }
            }
        }
    });

    let metrics = Arc::new(dashboards::EndpointMetrics::default());
    dashboards::spawn_resource_sampler(state.clone(), metrics.clone());
    let app = build_router_with_metrics(state.clone(), metrics.clone());
    let listener = runtime::bind_tcp_listener(&cfg.host, cfg.port).await?;
    let local_addr = listener.local_addr()?;
    info!(
        addr = %local_addr,
        base_path = %base_path,
        ui_port = ?ui_port,
        internal_worker = cfg.internal_worker,
        in_container = cfg.in_container,
        data_dir = %cfg.data_dir.display(),
        "Helm server listening"
    );

    // Optional dedicated UI listener port
    let mut ui_task_handle = None;
    if let Some(uport) = ui_port {
        let ui_state = state.clone();
        let ui_host = cfg.host.clone();
        let ui_shutdown_rx = runtime_ctx.subscribe_restart();
        // Bind initially before returning so any bind conflict fails startup immediately.
        let initial_ui_listener = runtime::bind_tcp_listener(&ui_host, uport).await?;
        let bound_ui_addr = initial_ui_listener.local_addr()?;
        info!(addr = %bound_ui_addr, "Helm dedicated UI listener bound");
        ui_task_handle = Some(tokio::spawn(async move {
            let mut next_listener = Some(initial_ui_listener);
            loop {
                if ui_shutdown_rx.borrow().is_some() {
                    break;
                }
                let listener = match next_listener.take() {
                    Some(l) => l,
                    None => match runtime::bind_tcp_listener(&ui_host, uport).await {
                        Ok(l) => {
                            info!(port = uport, "Helm dedicated UI listener rebound after restart");
                            l
                        }
                        Err(err) => {
                            warn!(%err, port = uport, "Failed to rebind dedicated UI listener; retrying");
                            tokio::time::sleep(Duration::from_millis(250)).await;
                            continue;
                        }
                    },
                };
                let ui_app = ui_router_with_metrics(ui_state.clone(), metrics.clone());
                let notify = ui_state.runtime.ui_restart_notify.clone();
                let mut stop_rx = ui_shutdown_rx.clone();
                let stop = async move {
                    tokio::select! {
                        _ = notify.notified() => {}
                        _ = stop_rx.wait_for(|request| request.is_some()) => {}
                    }
                }.shared();
                let serve = std::future::IntoFuture::into_future(axum::serve(
                    listener,
                    ui_app.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .with_graceful_shutdown(stop.clone()));
                tokio::pin!(serve);
                let serve_res = tokio::select! {
                    result = &mut serve => result,
                    _ = stop => {
                        match tokio::time::timeout(Duration::from_secs(3), &mut serve).await {
                            Ok(result) => result,
                            Err(_) => {
                                warn!("UI connections remained open after the managed restart deadline");
                                Ok(())
                            }
                        }
                    }
                };
                if let Err(err) = serve_res {
                    warn!(%err, "Dedicated UI listener exited with error");
                }
                if ui_shutdown_rx.borrow().is_some() {
                    break;
                }
            }
        }));
    }

    // Opt-in browser launch once after listener(s) are ready
    if cfg.open_browser {
        let launch_port = ui_port.unwrap_or(local_addr.port());
        let url = runtime::build_local_access_url(&cfg.host, launch_port, &base_path);
        match runtime::launch_browser_once(&url) {
            Ok(_) => info!(%url, "Launched browser at startup"),
            Err(err) => warn!(%err, %url, "Failed to launch browser at startup"),
        }
    }

    updater::spawn_auto_update_scheduler(state.clone());

    let mut shutdown_rx = runtime_ctx.subscribe_restart();
    let serve = std::future::IntoFuture::into_future(axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        let _ = shutdown_rx.wait_for(|request| request.is_some()).await;
    }));
    tokio::pin!(serve);
    let mut restart_waiter = restart_rx.clone();
    tokio::select! {
        result = &mut serve => result?,
        _ = restart_waiter.wait_for(|request| request.is_some()) => {
            match tokio::time::timeout(Duration::from_secs(3), &mut serve).await {
                Ok(result) => result?,
                Err(_) => warn!("HTTP connections remained open after the managed restart deadline"),
            }
        }
    }

    if let Some(handle) = ui_task_handle {
        let _ = tokio::time::timeout(Duration::from_secs(3), handle).await;
    }

    // Ensure helper child processes are cleanly terminated on managed restart.
    let _ = state.workers.cancel_all_embedded_jobs().await;
    let terminated = helm_media::process_registry::terminate_tracked_processes();
    if terminated > 0 {
        info!(terminated, "Terminated active media helper processes before restart");
    }

    if let Some(req) = restart_rx.borrow().clone() {
        let restart_mode = std::env::var("HELM_RESTART_MODE").unwrap_or_default();
        if cfg.in_container || restart_mode.eq_ignore_ascii_case("exit") {
            info!(
                reason = %req.reason,
                "Exiting cleanly for container/supervisor restart"
            );
            return Ok(());
        }
        let target_exe = match req.target_binary {
            Some(path) if path.is_file() => path,
            _ => std::env::current_exe()?,
        };
        info!(
            reason = %req.reason,
            executable = %target_exe.display(),
            "Re-executing Helm server binary for managed restart"
        );
        let mut cmd = std::process::Command::new(&target_exe);
        let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
        let has_cli_web_dir = args
            .iter()
            .any(|a| a == "--web-dir" || a.to_string_lossy().starts_with("--web-dir="));
        cmd.args(&args);
        if let Some(web_dir) = req.target_web_dir.filter(|p| p.join("index.html").is_file()) {
            if !has_cli_web_dir {
                cmd.env("HELM_WEB_DIR", web_dir);
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            let err = cmd.exec();
            return Err(anyhow::anyhow!(
                "Failed to exec '{}' during managed restart: {err}",
                target_exe.display()
            ));
        }
        #[cfg(not(unix))]
        {
            cmd.spawn()?;
            return Ok(());
        }
    }

    Ok(())
}

fn build_api_router(state: AppState, include_worker_endpoints: bool, endpoint_metrics: Arc<dashboards::EndpointMetrics>) -> Router<AppState> {
    let mut api = Router::new()
        .route("/events", get(sse_events))
        .route("/dashboard", get(get_dashboard))
        .route("/analytics", get(get_analytics))
        .route("/stats/query", get(query_performance))
        .route(
            "/stats/space-saved",
            get(storage_history).post(add_storage_change),
        )
        .route("/analytics/export.csv", get(export_analytics_csv))
        .route("/duplicates", get(get_duplicates))
        .route("/duplicates/scan", post(scan_duplicates))
        .route("/libraries", get(list_libraries).post(create_library))
        .route(
            "/libraries/{id}",
            get(get_library)
                .patch(update_library)
                .delete(delete_library),
        )
        .route("/libraries/{id}/clone", post(library_config::clone_library))
        .route("/libraries/{id}/copy-settings", post(library_config::copy_settings))
        .route("/libraries/priorities", patch(library_config::update_priorities))
        .route("/libraries/{id}/status", get(library_status::get_library_status))
        .route("/config-history", get(library_config::deleted))
        .route("/config-history/{kind}/{id}/{revision}/recover", post(library_config::recover))
        .route("/libraries/{id}/probe", post(source_probe::probe))
        .route("/libraries/{id}/scan", post(trigger_library_scan))
        .route("/libraries/{id}/revisions", get(list_library_revisions))
        .route(
            "/libraries/{id}/revisions/{revision}/restore",
            post(restore_library_revision),
        )
        .route("/files", get(list_files))
        .route("/files/bulk", post(bulk_file_action))
        .route("/files/selection", post(file_selection))
        .route("/files/export.csv", get(export_files))
        .route("/system/cache", get(cache::list).post(cache::clean))
        .route("/staging/selection", get(staged_selection))
        .route("/staging/capacity", get(staging_capacity))
        .route("/staging/preview", post(staging_preview))
        .route("/files/{id}", get(get_file).delete(delete_file))
        .route("/files/{id}/move", post(file_recovery::move_file))
        .route("/files/{id}/download", get(file_recovery::download))
        .route("/files/{id}/requeue", post(requeue_file))
        .route("/files/{id}/health-check", post(queue_health_check))
        .route("/files/{id}/rescan", post(rescan_file))
        .route("/files/{id}/sample", post(sample::create_file_sample))
        .route("/files/{id}/release-intake", post(release_intake))
        .route("/files/{id}/priority", patch(update_file_priority))
        .route("/files/{id}/verdict", post(file_staging_verdict))
        .route(
            "/files/{id}/quarantine",
            post(quarantine_file_handler).delete(delete_quarantined_file_handler),
        )
        .route(
            "/files/{id}/quarantine/restore",
            post(restore_quarantined_file_handler),
        )
        .route("/jobs", get(list_jobs))
        .route("/jobs/storage", get(report_search::job_reports_storage))
        .route("/jobs/delete", post(report_search::delete_bulk_job_reports))
        .route("/jobs/search-logs", get(report_search::search_job_logs))
        .route(
            "/jobs/{id}",
            get(get_job).delete(report_search::delete_single_job_report),
        )
        .route("/jobs/{id}/log", get(get_job_log))
        .route(
            "/jobs/{id}/download",
            get(report_search::download_job_report),
        )
        .route("/jobs/{id}/cancel", post(cancel_job))
        .route("/blocks", get(list_blocks))
        .route("/flows", get(list_flows).post(create_flow))
        .route("/flows/templates", get(list_flow_templates))
        .route("/flows/templates/install", post(install_missing_flow_templates))
        .route("/flows/import", post(import_flow_bundle))
        .route(
            "/flows/{id}",
            get(get_flow).patch(update_flow).delete(delete_flow),
        )
        .route("/flows/{id}/revisions", get(list_flow_revisions))
        .route(
            "/flows/{id}/revisions/{revision}/restore",
            post(restore_flow_revision),
        )
        .route("/flows/{id}/export", get(export_flow_bundle))
        .route("/flows/{id}/simulate", post(simulate_flow_handler))
        .route("/profiles/presets", get(list_profile_presets))
        .route("/profiles/validate", post(validate_profile_bundle))
        .route("/automations", get(list_automations).post(create_automation))
        .route("/automation-runs", get(list_all_automation_runs))
        .route(
            "/automations/{id}",
            get(automation_controls::get).patch(update_automation).delete(delete_automation),
        )
        .route("/automation-runs/{id}/items", get(automation_controls::details))
        .route("/automation-runs/clear", post(automation_controls::clear))
        .route("/automations/{id}/run", post(run_automation_now))
        .route("/automations/{id}/runs", get(list_automation_runs_by_id))
        .route("/nodes", get(list_nodes))
        .route("/nodes/version-check", post(system_ops::check_nodes_version))
        .route(
            "/nodes/tokens",
            get(list_enrollment_tokens).post(create_enrollment_token),
        )
        .route(
            "/nodes/tokens/{id}",
            delete(delete_enrollment_token),
        )
        .route(
            "/nodes/tokens/{id}/revoke",
            post(revoke_enrollment_token),
        )
        .route("/nodes/{id}", patch(update_node).delete(delete_node))
        .route("/nodes/{id}/redetect", post(redetect_node))
        .route("/nodes/{id}/test-mappings", post(test_node_mappings))
        .route("/system/capabilities", get(get_capabilities))
        .route("/system/runtime", get(runtime::get_runtime_info))
        .route("/system/version", get(system_ops::get_system_version))
        .route("/system/processes", get(system_ops::get_process_info))
        .route("/system/restart", post(system_ops::restart_server))
        .route("/system/restart-ui", post(system_ops::restart_ui))
        .route("/updater/status", get(updater::get_updater_status))
        .route("/updater/policy", put(updater::put_updater_policy))
        .route("/updater/check", post(updater::check_updates))
        .route("/updater/packages", post(updater::list_update_packages))
        .route("/updater/install", post(updater::install_update))
        .route("/updater/relaunch", post(updater::relaunch_update))
        .route("/updater/reset", post(updater::reset_updater_state))
        .route("/system/settings", get(get_settings).put(put_settings))
        .route("/system/settings/schema", get(diagnostics::get_settings_schema))
        .route(
            "/system/time",
            get(diagnostics::get_server_time).post(diagnostics::get_server_time),
        )
        .route("/system/debug", get(diagnostics::get_system_debug))
        .route(
            "/system/debug/{category}",
            get(diagnostics::get_system_debug_category),
        )
        .route(
            "/system/db-status",
            get(diagnostics::get_db_statuses).post(diagnostics::get_db_statuses),
        )
        .route("/system/db-smoke", get(diagnostics::get_db_smoke))
        .route("/system/db-export", post(diagnostics::db_export_readonly))
        .route("/system/tool-help/{tool}", get(diagnostics::get_tool_help))
        .route(
            "/system/variables",
            get(get_global_variables).put(put_global_variables),
        )
        .route("/system/waiting-reasons", get(get_waiting_reasons))
        .route("/handoffs", get(list_active_handoffs))
        .route("/system/backup", post(backup_status::create_backup))
        .route("/system/backups", get(phase4_routes::list_backups))
        .route(
            "/system/backups/status",
            get(backup_status::get_backup_status),
        )
        .route(
            "/system/backups/reset-status",
            post(backup_status::reset_backup_status),
        )
        .route(
            "/system/backups/schedule",
            get(phase4_routes::get_backup_schedule).put(phase4_routes::put_backup_schedule),
        )
        .route(
            "/system/backups/run-scheduled",
            post(phase4_routes::run_scheduled_backup_now),
        )
        .route(
            "/system/backups/{name}/download",
            get(phase4_routes::download_backup),
        )
        .route(
            "/system/backups/{name}",
            delete(phase4_routes::delete_backup),
        )
        .route(
            "/system/backups/{name}/restore",
            post(phase4_routes::restore_backup),
        )
        .route(
            "/plugins",
            get(phase4_routes::list_plugins).post(phase4_routes::create_plugin),
        )
        .route("/plugins/repository", get(plugin_repository::status).post(plugin_repository::update)
            .layer(DefaultBodyLimit::max(4 * 1024 * 1024 + 1024)))
        .route("/plugins/stacks/{id}", get(plugin_stacks::read).put(plugin_stacks::save))
        .route("/plugins/registry", get(phase4_routes::list_plugin_registry))
        .route(
            "/plugins/registry/{slug}/install",
            post(phase4_routes::install_registry_plugin),
        )
        .route(
            "/plugins/{id}",
            patch(phase4_routes::update_plugin).delete(phase4_routes::delete_plugin),
        )
        .route("/plugins/{id}/test", post(phase4_routes::test_plugin))
        .route("/plugins/{id}/details", post(phase4_routes::plugin_details))
        .route(
            "/integrations",
            get(phase4_routes::list_integrations).post(phase4_routes::create_integration),
        )
        .route(
            "/integrations/{id}",
            patch(phase4_routes::update_integration).delete(phase4_routes::delete_integration),
        )
        .route(
            "/integrations/{id}/test",
            post(phase4_routes::test_integration_handler),
        )
        .route("/notifications", get(phase4_routes::get_notifications_config))
        .route(
            "/notifications/discord",
            put(phase4_routes::update_discord_notification),
        )
        .route(
            "/notifications/test",
            post(phase4_routes::test_notification_handler),
        )
        .route("/external/inform", post(external::external_inform))
        .route("/external/autoscan", post(external::external_autoscan))
        .route("/external/status", get(external::external_widget_status))
        .route("/mcp", post(mcp::handle_mcp_rpc))
        .route(
            "/mcp/settings",
            get(mcp::get_mcp_settings).put(mcp::update_mcp_settings),
        )
        .route(
            "/servers",
            get(servers::list_remote_servers).post(servers::add_remote_server),
        )
        .route("/servers/summary", get(servers::get_servers_summary))
        .route("/servers/{id}", delete(servers::delete_remote_server))
        .route("/auth/status", get(auth::get_auth_status))
        .route("/auth/verify", get(auth::verify_auth_token))
        .route("/openapi.json", get(openapi::get_openapi_spec))
        .route("/docs", get(openapi::get_interactive_docs))
        .route("/auth/setup", post(auth::setup_initial_admin))
        .route("/auth/login", post(auth::login))
        .route("/auth/logout", post(auth::logout))
        .route(
            "/auth/oidc/config",
            get(oidc::get_oidc_config).put(oidc::update_oidc_config),
        )
        .route("/auth/oidc/login", get(oidc::oidc_login))
        .route("/auth/oidc/callback", get(oidc::oidc_callback))
        .route("/auth/sso/providers", get(oidc::list_sso_providers))
        .route(
            "/auth/sso/providers/public",
            get(oidc::list_public_sso_providers),
        )
        .route(
            "/auth/sso/providers/google/import-json",
            post(oidc::import_google_oauth_json),
        )
        .route(
            "/auth/sso/providers/{provider}",
            put(oidc::update_sso_provider),
        )
        .route(
            "/auth/sso/{provider}/login",
            get(oidc::sso_provider_login_get).post(oidc::sso_provider_login_post),
        )
        .route(
            "/auth/sso/{provider}/callback",
            get(oidc::sso_provider_callback),
        )
        .route(
            "/auth/sso/{provider}/link",
            get(oidc::sso_provider_link_get)
                .post(oidc::sso_provider_link_post)
                .delete(oidc::sso_provider_unlink),
        )
        .route(
            "/auth/sso/{provider}/unlink",
            post(oidc::sso_provider_unlink),
        )
        .route("/auth/me/login-methods", get(auth::me_login_methods))
        .route(
            "/auth/password-login/disable",
            post(auth::disable_own_password_login),
        )
        .route(
            "/auth/password-login/enable",
            post(auth::enable_own_password_login),
        )
        .route("/auth/change-password", post(auth::change_password))
        .route("/auth/mode", post(auth::set_auth_mode))
        .route("/auth/users", get(auth::list_users).post(auth::create_user))
        .route("/auth/users/{id}", delete(auth::delete_user).patch(auth::set_user_role).get(auth::get_user))
        .route(
            "/auth/users/{id}/login-methods",
            get(auth::login_methods).put(auth::update_user_login_methods),
        )
        .route(
            "/auth/users/{id}/sso/{provider}",
            delete(auth::admin_unlink_user_sso),
        )
        .route("/auth/users/{id}/reset-password", post(auth::reset_user_password))
        .route(
            "/auth/api-keys",
            get(auth::list_api_keys).post(auth::create_api_key),
        )
        .route("/auth/api-keys/{id}", delete(auth::delete_api_key).patch(auth::rename_api_key))
        .route("/fs/list", get(list_directory))
        .merge(tdarr::routes())
        .merge(library_maintenance::routes())
        .merge(node_controls::routes())
        .merge(dashboards::routes())
        .merge(help_console::routes())
        .merge(onboarding::routes());

    let api_v2 = Router::new()
        .route("/status", get(external::external_widget_status))
        .route("/is-server-alive", post(external::is_server_alive))
        .route("/get-time-now", post(diagnostics::get_server_time))
        .route("/debug", get(diagnostics::get_system_debug))
        .route(
            "/debug-vars/{category}",
            get(diagnostics::get_system_debug_category),
        )
        .route("/get-db-statuses", post(diagnostics::get_db_statuses))
        .route("/rust/db-smoke", get(diagnostics::get_db_smoke))
        .route("/cruddb", post(diagnostics::db_export_readonly))
        .route("/create-sample", post(sample::create_sample_v2))
        .route("/mcp", post(mcp::handle_mcp_rpc))
        .route("/mcp-settings", get(mcp::get_mcp_settings))
        .route("/admin/mcp-settings", post(mcp::update_mcp_settings));

    if include_worker_endpoints {
        api = api
            .route("/nodes/ws", get(nodes_ws::node_ws_upgrade))
            .route(
                "/relay/jobs/{job_id}/source",
                get(nodes_ws::relay_download_source),
            )
            .route(
                "/relay/jobs/{job_id}/output",
                put(nodes_ws::relay_upload_output).layer(DefaultBodyLimit::disable()),
            );
    } else {
        api = api
            .route("/nodes/ws", get(serve_worker_port_only))
            .route("/relay/jobs/{job_id}/source", get(serve_worker_port_only))
            .route("/relay/jobs/{job_id}/output", put(serve_worker_port_only));
    }

    Router::new()
        .nest("/api/v1", api)
        .nest("/api/v2", api_v2)
        .layer(middleware::from_fn_with_state(state, auth::auth_middleware))
        .layer(middleware::from_fn(dashboards::track_endpoint_latency))
        .layer(axum::Extension(endpoint_metrics))
}

pub fn build_router(state: AppState) -> Router {
    build_router_with_metrics(state, Arc::default())
}

fn build_router_with_metrics(state: AppState, metrics: Arc<dashboards::EndpointMetrics>) -> Router {
    let api = build_api_router(state.clone(), true, metrics);
    let base_path = state.runtime.base_path.clone();
    let separate_ui = state.runtime.ui_port.is_some();

    let mut inner = Router::new()
        .route("/health", get(health))
        .merge(api);

    if separate_ui {
        inner = inner
            .route("/", get(serve_api_port_notice))
            .fallback(serve_api_port_notice);
    } else {
        inner = inner
            .route("/", get(serve_web_asset))
            .fallback(serve_web_asset);
    }

    let router = if base_path.is_empty() {
        inner
    } else {
        let trailing = format!("{base_path}/");
        let base_root = if separate_ui {
            get(serve_api_port_notice)
        } else {
            get(serve_web_asset)
        };
        Router::new()
            .route("/health", get(health))
            .route(&trailing, base_root)
            .nest(&base_path, inner)
    };

    router
        .layer(CorsLayer::permissive())
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

/// Router for the optional dedicated UI listener port (`--ui-port`). Serves the Web UI,
/// `/health`, and console `/api/v1/*` routes while keeping remote worker WebSocket and relay
/// endpoints isolated on the main server port.
pub fn build_ui_router(state: AppState) -> Router {
    ui_router_with_metrics(state, Arc::default())
}

fn ui_router_with_metrics(state: AppState, metrics: Arc<dashboards::EndpointMetrics>) -> Router {
    let api = build_api_router(state.clone(), false, metrics);
    let base_path = state.runtime.base_path.clone();
    let combined = Router::new()
        .route("/", get(serve_web_asset))
        .route("/health", get(health))
        .merge(api)
        .fallback(serve_web_asset);

    let router = if base_path.is_empty() {
        combined
    } else {
        let trailing = format!("{base_path}/");
        Router::new()
            .route("/health", get(health))
            .route(&trailing, get(serve_web_asset))
            .nest(&base_path, combined)
    };

    router
        .layer(CorsLayer::permissive())
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

async fn serve_worker_port_only(State(state): State<AppState>) -> Response {
    (
        StatusCode::MISDIRECTED_REQUEST,
        Json(json!({
            "error": format!(
                "Worker signaling and relay traffic must connect to the main server port ({}), not the dedicated UI port.",
                state.runtime.port
            ),
            "serverPort": state.runtime.port,
        })),
    )
        .into_response()
}

async fn serve_api_port_notice(State(state): State<AppState>, uri: Uri) -> Response {
    if uri.path().starts_with("/api/") {
        return (StatusCode::NOT_FOUND, Json(json!({ "error": "Not found" }))).into_response();
    }
    let ui_port = state.runtime.ui_port.unwrap_or(state.runtime.port);
    (
        StatusCode::NOT_FOUND,
        Json(json!({
            "error": format!(
                "Web UI is served on dedicated UI port {ui_port} (this port serves API and worker traffic)."
            ),
            "uiPort": ui_port,
            "basePath": state.runtime.base_path,
        })),
    )
        .into_response()
}

// ─── Error helper ────────────────────────────────────────────────────────────

pub struct ApiError(pub StatusCode, pub String);

impl ApiError {
    pub fn bad_request(msg: impl Into<String>) -> Self {
        Self(StatusCode::BAD_REQUEST, msg.into())
    }
    pub fn not_found(msg: impl Into<String>) -> Self {
        Self(StatusCode::NOT_FOUND, msg.into())
    }
    pub fn conflict(msg: impl std::fmt::Display) -> Self {
        Self(StatusCode::CONFLICT, msg.to_string())
    }
    pub fn forbidden(msg: impl Into<String>) -> Self {
        Self(StatusCode::FORBIDDEN, msg.into())
    }
    pub fn internal(msg: impl Into<String>) -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR, msg.into())
    }
}

impl From<helm_worker::WorkerOpError> for ApiError {
    fn from(err: helm_worker::WorkerOpError) -> Self {
        use helm_worker::WorkerOpError::*;
        match err {
            NotFound(msg) => Self::not_found(msg),
            BadRequest(msg) => Self::bad_request(msg),
            Conflict(msg) => Self::conflict(msg),
            Internal(err) => err.into(),
        }
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(value: anyhow::Error) -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR, value.to_string())
    }
}

impl From<std::io::Error> for ApiError {
    fn from(value: std::io::Error) -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR, value.to_string())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

pub type ApiResult<T> = std::result::Result<Json<T>, ApiError>;

// ─── Handlers ────────────────────────────────────────────────────────────────

async fn health(State(state): State<AppState>, headers: HeaderMap) -> Json<serde_json::Value> {
    let auth_enabled = state.db.is_auth_enabled().await.unwrap_or(false);
    let show_data_dir = if !auth_enabled {
        true
    } else {
        auth::resolve_request_identity(&state, &headers)
            .await
            .ok()
            .flatten()
            .is_some()
    };
    let (slot, timezone) = helm_worker::current_schedule_slot_and_tz();
    let mut obj = json!({
        "serverScheduleSlot": slot,
        "serverTime": chrono::Local::now().to_rfc3339(),
        "serverTimezone": timezone,
        "ok": true,
        "name": "helm",
        "version": state.version,
        "uptimeSecs": state.started_at.elapsed().as_secs(),
        "authEnabled": auth_enabled,
        "internalWorker": state.runtime.internal_worker,
        "inContainer": state.runtime.in_container,
        "basePath": state.runtime.base_path,
        "uiPort": state.runtime.ui_port,
    });
    if show_data_dir {
        obj["dataDir"] = json!(state.data_dir.to_string_lossy());
        obj["homeDir"] = json!(state.runtime.home_dir.to_string_lossy());
        obj["logsDir"] = json!(state.runtime.logs_dir.to_string_lossy());
    }
    Json(obj)
}

async fn sse_events(
    State(state): State<AppState>,
) -> Sse<impl Stream<Item = std::result::Result<Event, Infallible>>> {
    let rx = state.events.subscribe();
    let stream = BroadcastStream::new(rx).filter_map(|item| match item {
        Ok(ev) => {
            let data = serde_json::to_string(&ev).unwrap_or_default();
            Some(Ok(Event::default().data(data)))
        }
        Err(_) => None,
    });
    Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("ping"),
    )
}

async fn get_dashboard(State(state): State<AppState>) -> ApiResult<DashboardSummary> {
    let mut summary = state
        .db
        .dashboard_summary(&state.version, state.started_at.elapsed().as_secs())
        .await?;
    summary.waiting_reasons = state.workers.compute_waiting_reasons().await.unwrap_or_default();
    Ok(Json(summary))
}

async fn get_waiting_reasons(
    State(state): State<AppState>,
) -> ApiResult<Vec<RoutingWaitingReason>> {
    Ok(Json(state.workers.compute_waiting_reasons().await?))
}

async fn list_active_handoffs(
    State(state): State<AppState>,
) -> ApiResult<Vec<FlowHandoffRecord>> {
    Ok(Json(state.db.list_active_flow_handoffs(100).await?))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AnalyticsQuery {
    range: Option<String>,
    library_id: Option<String>,
}

async fn query_performance(
    State(state): State<AppState>,
    Query(q): Query<helm_db::PerformanceQuery>,
) -> ApiResult<helm_db::Performance> {
    if q.window().is_none() {
        return Err(ApiError::bad_request("Invalid range, grouping, job type, source, script filter or row limit"));
    }
    Ok(Json(state.db.performance(&q, chrono::Utc::now()).await?))
}

async fn get_analytics(
    State(state): State<AppState>,
    Query(q): Query<AnalyticsQuery>,
) -> ApiResult<AnalyticsSummary> {
    let range = q.range.as_deref().unwrap_or("30d");
    Ok(Json(
        state
            .db
            .analytics_summary_filtered(range, q.library_id.as_deref())
            .await?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StorageQuery {
    range: Option<String>,
    library_id: Option<String>,
    node_id: Option<String>,
    worker_type: Option<String>,
}

async fn storage_history(
    State(state): State<AppState>,
    Query(q): Query<StorageQuery>,
) -> ApiResult<helm_db::StorageReport> {
    let range = q.range.as_deref().unwrap_or("all");
    if !matches!(range, "7d" | "30d" | "90d" | "all") {
        return Err(ApiError::bad_request("Expected range 7d, 30d, 90d or all"));
    }
    if !matches!(q.worker_type.as_deref(), None | Some("cpu" | "gpu")) {
        return Err(ApiError::bad_request("Expected workerType cpu or gpu"));
    }
    Ok(Json(
        state
            .db
            .storage_report(
                helm_db::storage_cutoff(range).as_deref(),
                q.library_id.as_deref(),
                q.node_id.as_deref(),
                q.worker_type.as_deref(),
            )
            .await?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StorageAdjustment {
    event_id: String,
    library_id: String,
    removed_bytes: i64,
    written_bytes: i64,
}

async fn add_storage_change(
    State(state): State<AppState>,
    Json(change): Json<StorageAdjustment>,
) -> ApiResult<serde_json::Value> {
    let id = change.event_id.trim();
    if id.is_empty() || id.len() > 128 {
        return Err(ApiError::bad_request("Expected eventId of 1 to 128 bytes"));
    }
    // Bound individual entries, including their contribution to SQLite SUM.
    if [change.removed_bytes, change.written_bytes]
        .iter()
        .any(|n| !(0..=1_i64 << 50).contains(n))
    {
        return Err(ApiError::bad_request(
            "Expected byte counts between zero and 1 PiB",
        ));
    }
    match state
        .db
        .record_storage_adjustment(
            id,
            &change.library_id,
            change.removed_bytes,
            change.written_bytes,
        )
        .await?
    {
        AdjustmentOutcome::Accepted => {}
        AdjustmentOutcome::UnknownLibrary => return Err(ApiError::not_found("Unknown library")),
        AdjustmentOutcome::Conflict => {
            return Err(ApiError::conflict(
                "eventId already used for a different storage change",
            ));
        }
    }
    Ok(Json(
        json!({ "eventId": id, "spaceSavedBytes": change.removed_bytes - change.written_bytes }),
    ))
}

fn csv_escape(field: &str) -> String {
    // Neutralize spreadsheet formula injection (Excel / Calc / Sheets) including leading whitespace/control chars
    let trimmed_start = field.trim_start_matches([' ', '\t', '\r', '\n']);
    let dangerous = field.starts_with(['=', '+', '-', '@', '\t', '\r'])
        || trimmed_start.starts_with(['=', '+', '-', '@']);
    let safe = if dangerous {
        format!("'{field}")
    } else {
        field.to_string()
    };
    if safe.contains(',') || safe.contains('"') || safe.contains('\n') || safe.contains('\r') {
        format!("\"{}\"", safe.replace('"', "\"\""))
    } else {
        safe
    }
}

async fn export_analytics_csv(
    State(state): State<AppState>,
    Query(q): Query<AnalyticsQuery>,
) -> std::result::Result<Response, ApiError> {
    let range = q.range.as_deref().unwrap_or("30d");
    let summary = state
        .db
        .analytics_summary_filtered(range, q.library_id.as_deref())
        .await?;

    let mut csv = String::new();
    csv.push_str("# Daily Throughput & Space Saved\n");
    csv.push_str("date,completed_jobs,failed_jobs,space_saved_bytes,cumulative_saved_bytes\n");
    for pt in &summary.history_series {
        csv.push_str(&format!(
            "{},{},{},{},{}\n",
            csv_escape(&pt.date),
            pt.completed_jobs,
            pt.failed_jobs,
            pt.space_saved_bytes,
            pt.cumulative_saved_bytes
        ));
    }
    csv.push_str("\n# Node Throughput & Success Rate\n");
    csv.push_str("node_id,node_name,total_jobs,completed_jobs,failed_jobs,cancelled_jobs,success_rate_pct,space_saved_bytes\n");
    for n in &summary.node_throughput {
        csv.push_str(&format!(
            "{},{},{},{},{},{},{:.1},{}\n",
            csv_escape(&n.node_id),
            csv_escape(&n.node_name),
            n.total_jobs,
            n.completed_jobs,
            n.failed_jobs,
            n.cancelled_jobs,
            n.success_rate_pct,
            n.space_saved_bytes
        ));
    }
    csv.push_str("\n# Library Space Savings\n");
    csv.push_str("library_id,library_name,file_count,current_size_bytes,original_size_bytes,space_saved_bytes\n");
    for l in &summary.by_library {
        csv.push_str(&format!(
            "{},{},{},{},{},{}\n",
            csv_escape(&l.library_id),
            csv_escape(&l.library_name),
            l.file_count,
            l.current_size_bytes,
            l.original_size_bytes,
            l.space_saved_bytes
        ));
    }

    csv.push_str("\n# Storage totals\n");
    csv.push_str("reclaimed_bytes,growth_bytes,net_saved_bytes,attempted_savings_bytes,legacy_estimate_bytes_all_time\n");
    csv.push_str(&format!(
        "{},{},{},{},{}\n",
        summary.reclaimed_bytes,
        summary.growth_bytes,
        summary.space_saved_bytes,
        summary.attempted_savings_bytes,
        summary
            .legacy_estimate_bytes
            .map(|v| v.to_string())
            .unwrap_or_default()
    ));

    let filename = format!("helm-analytics-{}.csv", summary.range);
    let mut resp = Response::new(axum::body::Body::from(csv));
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    if let Ok(cd) = header::HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        resp.headers_mut().insert(header::CONTENT_DISPOSITION, cd);
    }
    Ok(resp)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DuplicatesQuery {
    library_id: Option<String>,
}

async fn get_duplicates(
    State(state): State<AppState>,
    Query(q): Query<DuplicatesQuery>,
) -> ApiResult<DuplicateReport> {
    Ok(Json(
        state.db.duplicate_report(q.library_id.as_deref()).await?,
    ))
}

fn metadata_mtime_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn metadata_inode_key(meta: &std::fs::Metadata) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(format!("{}:{}", meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

fn compute_file_fingerprint_blocking(
    path: &Path,
    full_mode: bool,
) -> std::io::Result<(Option<String>, String, &'static str, i64, i64)> {
    use sha2::{Digest, Sha256};
    use std::io::{Read, Seek, SeekFrom};

    // Open descriptor first and compare identity before & after hashing so concurrent replacement
    // or writes cannot store a stale fingerprint for a newer file version.
    let mut file = std::fs::File::open(path)?;
    let before = file.metadata()?;
    let len = before.len();
    let mtime_before = metadata_mtime_ms(&before);
    let inode_before = metadata_inode_key(&before);

    let mut hasher = Sha256::new();
    const SAMPLE_CHUNK: usize = 64 * 1024;
    let effective_mode = if full_mode || len <= (SAMPLE_CHUNK as u64) * 3 {
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        "full"
    } else {
        // Sampled fingerprint: size header + first 64 KiB + middle 64 KiB + last 64 KiB
        hasher.update(len.to_le_bytes());
        let mut buf = vec![0u8; SAMPLE_CHUNK];
        let offsets = [
            0u64,
            (len / 2).saturating_sub((SAMPLE_CHUNK / 2) as u64),
            len - SAMPLE_CHUNK as u64,
        ];
        for off in offsets {
            file.seek(SeekFrom::Start(off))?;
            let mut remaining = SAMPLE_CHUNK;
            while remaining > 0 {
                let n = file.read(&mut buf[..remaining])?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
                remaining -= n;
            }
        }
        "sampled"
    };

    let after_fd = file.metadata()?;
    let after_path = std::fs::metadata(path)?;
    if after_fd.len() != len
        || metadata_mtime_ms(&after_fd) != mtime_before
        || metadata_inode_key(&after_fd) != inode_before
        || after_path.len() != len
        || metadata_mtime_ms(&after_path) != mtime_before
        || metadata_inode_key(&after_path) != inode_before
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Interrupted,
            "File changed during fingerprint hashing",
        ));
    }

    Ok((
        inode_before,
        hex::encode(hasher.finalize()),
        effective_mode,
        len as i64,
        mtime_before,
    ))
}

async fn scan_duplicates(
    State(state): State<AppState>,
    body: Option<Json<DuplicateScanRequest>>,
) -> ApiResult<DuplicateScanResult> {
    let req = body.map(|Json(v)| v).unwrap_or_default();
    let mode = match req
        .mode
        .as_deref()
        .unwrap_or("sampled")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "full" => "full",
        _ => "sampled",
    };
    let full_mode = mode == "full";
    let files = state
        .db
        .list_files_for_duplicate_scan(req.library_id.as_deref())
        .await?;
    let scanned_files = files.len();
    let mut hashed_files = 0usize;
    let mut skipped_unreadable = 0usize;

    for (file_id, abs_path, expected_size, expected_mtime, existing_inode_key, existing_hash_mode) in
        files
    {
        let p = PathBuf::from(&abs_path);
        // Preserve already-verified full SHA-256 hashes during quick sampled scans ONLY when the
        // physical file identity (size + mtime + non-null inode) matches the stored fingerprint.
        let keep_full = !full_mode
            && existing_hash_mode.as_deref() == Some("full")
            && existing_inode_key.is_some();
        let fp_res = tokio::task::spawn_blocking(
            move || -> std::io::Result<(Option<String>, Option<String>, &'static str, i64, i64)> {
                if keep_full {
                    let meta = std::fs::metadata(&p)?;
                    let actual_size = meta.len() as i64;
                    let actual_mtime = metadata_mtime_ms(&meta);
                    let inode = metadata_inode_key(&meta);
                    if actual_size == expected_size
                        && actual_mtime == expected_mtime
                        && inode.is_some()
                        && inode == existing_inode_key
                    {
                        return Ok((inode, None, "sampled", actual_size, actual_mtime));
                    }
                }
                let (inode, hash, eff_mode, actual_size, actual_mtime) =
                    compute_file_fingerprint_blocking(&p, full_mode)?;
                Ok((inode, Some(hash), eff_mode, actual_size, actual_mtime))
            },
        )
        .await
        .map_err(|e| anyhow::anyhow!("Fingerprint task panicked: {e}"))?;
        match fp_res {
            Ok((inode_key, hash, eff_mode, actual_size, actual_mtime)) => {
                if actual_size != expected_size || actual_mtime != expected_mtime {
                    skipped_unreadable += 1;
                    continue;
                }
                if state
                    .db
                    .update_file_fingerprint_if_unchanged(
                        &file_id,
                        expected_size,
                        expected_mtime,
                        inode_key.as_deref(),
                        hash.as_deref(),
                        Some(eff_mode),
                    )
                    .await?
                {
                    hashed_files += 1;
                } else {
                    skipped_unreadable += 1;
                }
            }
            Err(_) => {
                skipped_unreadable += 1;
            }
        }
    }

    let report = state
        .db
        .duplicate_report(req.library_id.as_deref())
        .await?;
    Ok(Json(DuplicateScanResult {
        mode: mode.to_string(),
        scanned_files,
        hashed_files,
        skipped_unreadable,
        report,
    }))
}

// Libraries
async fn list_libraries(State(state): State<AppState>) -> ApiResult<Vec<Library>> {
    Ok(Json(state.db.list_libraries().await?))
}

async fn get_library(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Library> {
    let lib = state
        .db
        .get_library(&id)
        .await?
        .ok_or_else(|| ApiError::not_found("Library not found"))?;
    Ok(Json(lib))
}

fn normalize_path_for_compare(raw: &str) -> PathBuf {
    let p = PathBuf::from(raw.trim());
    std::fs::canonicalize(&p).unwrap_or(p)
}

fn validate_library_paths(
    source_paths: &[String],
    cache_dir: &str,
    output_dir: Option<&str>,
    quarantine_dir: Option<&str>,
) -> Result<(), ApiError> {
    let cache = normalize_path_for_compare(cache_dir);
    let out = output_dir
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_path_for_compare);
    let quarantine = quarantine_dir
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_path_for_compare);

    if let Some(q_p) = &quarantine {
        if *q_p == cache || q_p.starts_with(&cache) || cache.starts_with(q_p) {
            return Err(ApiError::bad_request(
                "Quarantine directory cannot overlap the library's cache directory",
            ));
        }
        if let Some(out_p) = &out {
            if q_p == out_p || q_p.starts_with(out_p) || out_p.starts_with(q_p) {
                return Err(ApiError::bad_request(
                    "Quarantine directory cannot overlap the library's output directory",
                ));
            }
        }
    }

    for src_raw in source_paths {
        let src = normalize_path_for_compare(src_raw);
        if src == cache || src.starts_with(&cache) {
            return Err(ApiError::bad_request(
                "Source path cannot equal or be inside the library's cache directory",
            ));
        }
        if let Some(out_p) = &out {
            if src == *out_p || src.starts_with(out_p) {
                return Err(ApiError::bad_request(
                    "Source path cannot equal or be inside the library's own output directory",
                ));
            }
        }
        if let Some(q_p) = &quarantine {
            if src == *q_p || src.starts_with(q_p) {
                return Err(ApiError::bad_request(
                    "Source path cannot equal or be inside the library's quarantine directory",
                ));
            }
        }
    }
    Ok(())
}

fn validate_scanner(threads: u32, delay: u32) -> Result<(), ApiError> {
    if !(1..=32).contains(&threads) {
        return Err(ApiError::bad_request(
            "Scanner concurrency must be between 1 and 32",
        ));
    }
    if delay > 2_592_000 {
        return Err(ApiError::bad_request("Intake delay cannot exceed 30 days"));
    }
    Ok(())
}

async fn create_library(
    State(state): State<AppState>,
    Json(req): Json<CreateLibraryRequest>,
) -> ApiResult<Library> {
    let lib = {
        let _guard = state.workers.lock_state().await;
        insert_library(&state, req).await?
    };
    let _ = state.watchers.sync_watchers().await;
    state.workers.notify_work();
    Ok(Json(lib))
}

// Caller holds the worker state lock through reference checks and insertion.
async fn insert_library(state: &AppState, mut req: CreateLibraryRequest) -> Result<Library, ApiError> {
    validate_library_settings(state, &mut req).await?;
    validate_library_paths(
        &req.source_paths,
        &req.cache_dir,
        req.output_dir.as_deref(),
        req.quarantine_dir.as_deref(),
    )?;
    Ok(state.db.create_library(req).await?)
}

async fn validate_library_settings(state: &AppState, req: &mut CreateLibraryRequest) -> Result<(), ApiError> {
    validate_scanner(req.scanner_threads, req.intake_delay_secs)?;
    if req.name.trim().is_empty() {
        return Err(ApiError::bad_request("Library name is required"));
    }
    if req.source_paths.is_empty() {
        return Err(ApiError::bad_request("At least one source path is required"));
    }
    if req.cache_dir.trim().is_empty() {
        return Err(ApiError::bad_request("Cache directory is required"));
    }
    if !(-1000..=1000).contains(&req.priority) {
        return Err(ApiError::bad_request(
            "Library priority must be between -1000 and 1000",
        ));
    }
    if req.staging_auto_expire_hours > 8760 {
        return Err(ApiError::bad_request(
            "Staged auto-expiry hours must be between 0 and 8760",
        ));
    }
    if req.auto_quarantine_corrupted
        && req
            .quarantine_dir
            .as_deref()
            .map(|s| s.trim().is_empty())
            .unwrap_or(true)
    {
        return Err(ApiError::bad_request(
            "A Quarantine Directory is required when Auto-Quarantine Corrupted Files is enabled",
        ));
    }
    req.transcode_profile.normalize();
    req.transcode_profile
        .validate_library_policy(
            req.staging_mode,
            req.staging_auto_expire_hours,
            req.flow_id.as_deref(),
        )
        .map_err(ApiError::bad_request)?;
    if let Err(msg) = req.transcode_profile.validate() {
        return Err(ApiError::bad_request(msg));
    }
    if let Some(ref policy) = req.health_check_policy {
        if let Err(msg) = policy.validate() {
            return Err(ApiError::bad_request(msg));
        }
    }
    if let Some(fid) = req.flow_id.as_deref().filter(|s| !s.trim().is_empty()) {
        if state.db.get_flow(fid).await?.is_none() {
            return Err(ApiError::bad_request(format!("Flow '{fid}' does not exist")));
        }
    }

    Ok(())
}

async fn apply_validated_library_update(
    state: &AppState,
    id: &str,
    mut req: UpdateLibraryRequest,
    custom_summary: Option<&str>,
) -> ApiResult<Library> {
    let _scan = state.watchers.library_lock(id).await.lock_owned().await;
    let guard = state.workers.lock_state().await;
    let existing = state
        .db
        .get_library(id)
        .await?
        .ok_or_else(|| ApiError::not_found("Library not found"))?;
    if let Some(profile) = req.transcode_profile.as_mut() {
        profile.normalize();
    }
    validate_update(state, &existing, &req).await?;
    let lib = {
        state
            .db
            .update_library_with_summary(id, req, custom_summary)
            .await?
            .ok_or_else(|| ApiError::not_found("Library not found"))?
    };
    drop(guard);
    let _ = state.watchers.sync_watchers().await;
    state.workers.notify_work();
    Ok(Json(lib))
}

async fn validate_update(state: &AppState, existing: &Library, req: &UpdateLibraryRequest) -> Result<(), ApiError> {
    let id = &existing.id;
    if let Some(name) = req.name.as_deref() {
        if name.trim().is_empty() {
            return Err(ApiError::bad_request("Library name is required"));
        }
    }
    validate_scanner(
        req.scanner_threads.unwrap_or(existing.scanner_threads),
        req.intake_delay_secs.unwrap_or(existing.intake_delay_secs),
    )?;
    let next_sources = req.source_paths.as_deref().unwrap_or(&existing.source_paths);
    let next_cache = req.cache_dir.as_deref().unwrap_or(&existing.cache_dir);
    let next_out: Option<&str> = match &req.output_dir {
        Some(opt) => opt.as_deref(),
        None => existing.output_dir.as_deref(),
    };
    if next_sources.is_empty() {
        return Err(ApiError::bad_request("At least one source path is required"));
    }
    if next_cache.trim().is_empty() {
        return Err(ApiError::bad_request("Cache directory is required"));
    }
    if (next_cache != existing.cache_dir
        || next_out != existing.output_dir.as_deref()
        || next_sources != existing.source_paths)
        && (state.workers.is_library_active(id).await || state.db.has_staged_files(id).await?)
    {
        return Err(ApiError::conflict(
            "Finish active jobs and review staged outputs before changing source, cache or output paths",
        ));
    }
    let next_quarantine: Option<&str> = match &req.quarantine_dir {
        Some(opt) => opt.as_deref(),
        None => existing.quarantine_dir.as_deref(),
    };
    let next_auto_quarantine = req
        .auto_quarantine_corrupted
        .unwrap_or(existing.auto_quarantine_corrupted);
    if let Some(hours) = req.staging_auto_expire_hours {
        if hours > 8760 {
            return Err(ApiError::bad_request(
                "Staged auto-expiry hours must be between 0 and 8760",
            ));
        }
    }
    if next_auto_quarantine
        && next_quarantine
            .map(|s| s.trim().is_empty())
            .unwrap_or(true)
    {
        return Err(ApiError::bad_request(
            "A Quarantine Directory is required when Auto-Quarantine Corrupted Files is enabled",
        ));
    }
    validate_library_paths(next_sources, next_cache, next_out, next_quarantine)?;

    // Do not allow changing or clearing quarantine_dir while files are still quarantined in it
    let quarantine_changed = req.quarantine_dir.is_some()
        && next_quarantine.map(str::trim).filter(|s| !s.is_empty())
            != existing
                .quarantine_dir
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
    if quarantine_changed || next_sources != existing.source_paths {
        if state.workers.is_library_active(id).await {
            return Err(ApiError::conflict(
                "Cannot change source or quarantine paths during active file operations",
            ));
        }
        if state.db.has_quarantined_files(id).await? {
            return Err(ApiError::conflict(
                "Restore or permanently delete quarantined files before changing source or quarantine paths",
            ));
        }
    }

    if let Some(prio) = req.priority {
        if !(-1000..=1000).contains(&prio) {
            return Err(ApiError::bad_request(
                "Library priority must be between -1000 and 1000",
            ));
        }
    }
    let next_profile = req
        .transcode_profile
        .as_ref()
        .unwrap_or(&existing.transcode_profile);
    if existing.transcode_profile.bilingual_episode != next_profile.bilingual_episode
        && (state.workers.is_library_active(id).await
            || state.db.has_active_flow_handoffs(id).await?
            || state.db.has_staged_files(id).await?)
    {
        return Err(ApiError::conflict(
            "Finish active jobs, Flow handoffs and staged reviews before switching bilingual episode mode",
        ));
    }
    next_profile
        .validate_library_policy(
            req.staging_mode.unwrap_or(existing.staging_mode),
            req.staging_auto_expire_hours
                .unwrap_or(existing.staging_auto_expire_hours),
            req.flow_id.as_ref().unwrap_or(&existing.flow_id).as_deref(),
        )
        .map_err(ApiError::bad_request)?;
    if let Some(profile) = &req.transcode_profile {
        if let Err(msg) = profile.validate() {
            return Err(ApiError::bad_request(msg));
        }
    }
    if let Some(ref policy) = req.health_check_policy {
        if let Err(msg) = policy.validate() {
            return Err(ApiError::bad_request(msg));
        }
    }
    if let Some(Some(fid)) = &req.flow_id {
        if !fid.trim().is_empty() && state.db.get_flow(fid).await?.is_none() {
            return Err(ApiError::bad_request(format!("Flow '{fid}' does not exist")));
        }
    }
    Ok(())
}

async fn update_library(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<UpdateLibraryRequest>,
) -> ApiResult<Library> {
    apply_validated_library_update(&state, &id, req, None).await
}

async fn list_library_revisions(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Vec<ConfigRevisionRecord>> {
    let revs = state
        .db
        .list_config_revisions(ConfigEntityType::Library, &id, 50)
        .await?;
    if revs.is_empty() && state.db.get_library(&id).await?.is_none() {
        return Err(ApiError::not_found("Library not found"));
    }
    Ok(Json(revs))
}

async fn restore_library_revision(
    State(state): State<AppState>,
    AxumPath((id, revision)): AxumPath<(String, i64)>,
) -> ApiResult<Library> {
    let rev = state
        .db
        .get_config_revision(ConfigEntityType::Library, &id, revision)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("Library revision #{revision} not found")))?;
    let snapshot: Library = serde_json::from_value(rev.snapshot).map_err(|e| {
        ApiError::bad_request(format!(
            "Stored library revision #{revision} snapshot is incompatible: {e}"
        ))
    })?;
    let restored_health_policy = snapshot.effective_health_policy();
    let req = UpdateLibraryRequest {
        name: Some(snapshot.name),
        source_paths: Some(snapshot.source_paths),
        cache_dir: Some(snapshot.cache_dir),
        output_dir: Some(snapshot.output_dir),
        container_filter: Some(snapshot.container_filter),
        exclude_patterns: Some(snapshot.exclude_patterns),
        folder_watch: Some(snapshot.folder_watch),
        scan_interval_secs: Some(snapshot.scan_interval_secs),
        intake_delay_secs: Some(snapshot.intake_delay_secs),
        skip_hardlinks: Some(snapshot.skip_hardlinks),
        scan_on_start: Some(snapshot.scan_on_start),
        scanner_threads: Some(snapshot.scanner_threads),
        paused: Some(snapshot.paused),
        staging_mode: Some(snapshot.staging_mode),
        max_staged_files: Some(snapshot.max_staged_files),
        min_cache_free_mib: Some(snapshot.min_cache_free_mib),
        staging_auto_expire_hours: Some(snapshot.staging_auto_expire_hours),
        staging_expire_action: Some(snapshot.staging_expire_action),
        quarantine_dir: Some(snapshot.quarantine_dir),
        auto_quarantine_corrupted: Some(snapshot.auto_quarantine_corrupted),
        schedule: Some(snapshot.schedule),
        health_check_mode: Some(snapshot.health_check_mode),
        health_check_gpu: Some(snapshot.health_check_gpu),
        health_check_policy: Some(restored_health_policy),
        transcode_profile: Some(snapshot.transcode_profile),
        flow_id: Some(snapshot.flow_id),
        priority: Some(snapshot.priority),
        queue_order: Some(snapshot.queue_order),
        required_node_tags: Some(snapshot.required_node_tags),
        variables: Some(snapshot.variables),
    };
    let summary = format!("Restored from revision #{revision}");
    apply_validated_library_update(&state, &id, req, Some(&summary)).await
}

async fn delete_library(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<serde_json::Value> {
    {
        let _scan = state.watchers.library_lock(&id).await.lock_owned().await;
        let _guard = state.workers.lock_state().await;
        if state.workers.is_library_active(&id).await {
            return Err(ApiError::conflict(
                "Cannot delete library while jobs are actively running in it; cancel active jobs first",
            ));
        }
        if state.db.has_quarantined_files(&id).await? {
            return Err(ApiError::conflict("Restore or permanently delete quarantined files before deleting this library"));
        }
        if state.db.has_staged_files(&id).await? {
            return Err(ApiError::conflict(
                "Review staged outputs before deleting this library",
            ));
        }
        let deleted = state.db.delete_library(&id).await?;
        if !deleted {
            return Err(ApiError::not_found("Library not found"));
        }
    }
    let _ = state.watchers.sync_watchers().await;
    Ok(Json(json!({ "deleted": true })))
}

#[derive(Deserialize, Default)]
struct ScanRequest {
    #[serde(default)]
    fresh: bool,
}

async fn trigger_library_scan(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    body: Option<Json<ScanRequest>>,
) -> ApiResult<ScanResult> {
    let lib = state
        .db
        .get_library(&id)
        .await?
        .ok_or_else(|| ApiError::not_found("Library not found"))?;
    let fresh = body.map(|b| b.fresh).unwrap_or(false);
    let res = state.watchers.scan_library(&lib.id, fresh).await?;
    state.workers.notify_work();
    Ok(Json(res))
}

// Files
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FilesQueryParams {
    library_id: Option<String>,
    status: Option<String>,
    health_status: Option<String>,
    audio_codec: Option<String>,
    min_bitrate_bps: Option<i64>,
    max_bitrate_bps: Option<i64>,
    min_duration_secs: Option<i64>,
    max_duration_secs: Option<i64>,
    search: Option<String>,
    video_codec: Option<String>,
    container: Option<String>,
    hdr: Option<String>,
    audio_language: Option<String>,
    min_audio_channels: Option<i64>,
    max_audio_channels: Option<i64>,
    closed_captions: Option<bool>,
    min_height: Option<i64>,
    max_height: Option<i64>,
    min_size_mb: Option<f64>,
    max_size_mb: Option<f64>,
    path_prefix: Option<String>,
    quarantined: Option<bool>,
    sort_by: Option<String>,
    sort_dir: Option<String>,
    #[serde(default = "default_limit")]
    limit: i64,
    #[serde(default)]
    offset: i64,
}

fn default_limit() -> i64 {
    50
}

async fn ensure_file_not_active(state: &AppState, file: &MediaFile) -> Result<(), ApiError> {
    if file.status == FileStatus::Processing || state.workers.is_file_active(&file.id).await {
        return Err(ApiError::conflict(
            "File is currently owned by an active worker; cancel the running job before modifying it",
        ));
    }
    Ok(())
}

async fn list_files(
    State(state): State<AppState>,
    Query(q): Query<FilesQueryParams>,
) -> ApiResult<PagedResult<MediaFile>> {
    Ok(Json(state.db.list_files(file_query(q)?).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SelectionRequest {
    filters: FilesQueryParams,
    action: helm_db::SelectionAction,
    preview_token: Option<String>,
}

async fn file_selection(
    State(state): State<AppState>,
    Json(req): Json<SelectionRequest>,
) -> ApiResult<helm_db::SelectionPreview> {
    let query = file_query(req.filters)?;
    let _guard = if req.preview_token.is_some() {
        Some(state.workers.lock_state().await)
    } else {
        None
    };
    let locked = state.workers.locked_file_ids().await;
    let result = state
        .db
        .file_selection(query, req.action, &locked, req.preview_token.as_deref())
        .await?
        .ok_or_else(|| {
            ApiError::conflict("Matching files changed. Preview the selection again.")
        })?;
    if result.affected > 0 {
        state.workers.notify_work();
    }
    Ok(Json(result))
}

async fn export_files(
    State(state): State<AppState>,
    Query(q): Query<FilesQueryParams>,
) -> Result<Response, ApiError> {
    let csv = state.db.export_file_selection(&file_query(q)?).await?;
    Ok((
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=helm-files.csv",
            ),
        ],
        csv,
    )
        .into_response())
}

fn file_query(q: FilesQueryParams) -> Result<FileQuery, ApiError> {
    for (name, min, max) in [
        ("bitrate", q.min_bitrate_bps, q.max_bitrate_bps),
        ("duration", q.min_duration_secs, q.max_duration_secs),
    ] {
        if min.is_some_and(|n| n < 0)
            || max.is_some_and(|n| n < 0)
            || min.zip(max).is_some_and(|(a, b)| a > b)
        {
            return Err(ApiError::bad_request(format!("Invalid {name} range")));
        }
    }
    if let Some(hdr) = q.hdr.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !matches!(
            hdr.to_ascii_lowercase().as_str(),
            "all" | "any_hdr" | "sdr" | "dolby_vision" | "hdr10"
        ) {
            return Err(ApiError::bad_request(format!(
                "Invalid hdr filter '{hdr}' (expected all, any_hdr, sdr, dolby_vision, or hdr10)"
            )));
        }
    }
    if let Some(sb) = q
        .sort_by
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !matches!(
            sb.to_ascii_lowercase().as_str(),
            "updated_at"
                | "created_at"
                | "size_bytes"
                | "file_name"
                | "relative_path"
                | "bitrate_bps"
                | "video_height"
                | "mtime_ms"
                | "staged_at"
                | "quarantined_at"
                | "queue_order"
        ) {
            return Err(ApiError::bad_request(format!("Invalid sortBy '{sb}'")));
        }
    }
    if let Some(sd) = q
        .sort_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !matches!(sd.to_ascii_lowercase().as_str(), "asc" | "desc") {
            return Err(ApiError::bad_request(format!(
                "Invalid sortDir '{sd}' (expected 'asc' or 'desc')"
            )));
        }
    }
    if let Some(min_h) = q.min_height {
        if min_h < 0 {
            return Err(ApiError::bad_request("minHeight must be non-negative"));
        }
    }
    if let Some(max_h) = q.max_height {
        if max_h < 0 {
            return Err(ApiError::bad_request("maxHeight must be non-negative"));
        }
    }
    if let (Some(min_h), Some(max_h)) = (q.min_height, q.max_height) {
        if min_h > max_h {
            return Err(ApiError::bad_request("minHeight cannot exceed maxHeight"));
        }
    }
    let min_size_bytes = match q.min_size_mb {
        Some(mb) if !mb.is_finite() || mb < 0.0 => {
            return Err(ApiError::bad_request(
                "minSizeMb must be a non-negative finite number",
            ));
        }
        Some(mb) => Some(((mb * 1024.0 * 1024.0).ceil()).min(i64::MAX as f64) as i64),
        None => None,
    };
    let max_size_bytes = match q.max_size_mb {
        Some(mb) if !mb.is_finite() || mb < 0.0 => {
            return Err(ApiError::bad_request(
                "maxSizeMb must be a non-negative finite number",
            ));
        }
        Some(mb) => Some(((mb * 1024.0 * 1024.0).floor()).min(i64::MAX as f64) as i64),
        None => None,
    };
    if let (Some(min_mb), Some(max_mb)) = (q.min_size_mb, q.max_size_mb) {
        if min_mb > max_mb {
            return Err(ApiError::bad_request("minSizeMb cannot exceed maxSizeMb"));
        }
    }
    if let Some(min_ch) = q.min_audio_channels {
        if min_ch < 0 {
            return Err(ApiError::bad_request(
                "minAudioChannels must be non-negative",
            ));
        }
    }
    if let Some(max_ch) = q.max_audio_channels {
        if max_ch < 0 {
            return Err(ApiError::bad_request(
                "maxAudioChannels must be non-negative",
            ));
        }
    }
    if let (Some(min_ch), Some(max_ch)) = (q.min_audio_channels, q.max_audio_channels) {
        if min_ch > max_ch {
            return Err(ApiError::bad_request(
                "minAudioChannels cannot exceed maxAudioChannels",
            ));
        }
    }
    Ok(FileQuery {
        audio_codec: q.audio_codec,
        min_bitrate_bps: q.min_bitrate_bps,
        max_bitrate_bps: q.max_bitrate_bps,
        min_duration_secs: q.min_duration_secs,
        max_duration_secs: q.max_duration_secs,

        library_id: q.library_id,
        status: q.status,
        health_status: q.health_status,
        search: q.search,
        video_codec: q.video_codec,
        container: q.container,
        hdr: q.hdr,
        audio_language: q.audio_language,
        min_audio_channels: q.min_audio_channels,
        max_audio_channels: q.max_audio_channels,
        closed_captions: q.closed_captions,
        min_height: q.min_height,
        max_height: q.max_height,
        min_size_bytes,
        max_size_bytes,
        path_prefix: q.path_prefix,
        quarantined: q.quarantined,
        sort_by: q.sort_by,
        sort_dir: q.sort_dir,
        limit: q.limit,
        offset: q.offset,
    })
}

async fn update_file_priority(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<UpdateFilePriorityRequest>,
) -> ApiResult<MediaFile> {
    let updated = if let Some(p) = req.priority {
        if !(-1000..=1000).contains(&p) {
            return Err(ApiError::bad_request(
                "File queue priority must be between -1000 and 1000",
            ));
        }
        state.db.update_file_queue_priority(&id, p).await?
    } else if let Some(action) = req.action.as_deref().map(str::trim) {
        match action {
            "bump" => state.db.adjust_file_queue_priority(&id, 100).await?,
            "defer" => state.db.adjust_file_queue_priority(&id, -100).await?,
            "reset" => state.db.update_file_queue_priority(&id, 0).await?,
            other => {
                return Err(ApiError::bad_request(format!(
                    "Unknown priority action '{other}' (expected bump, defer, or reset)"
                )));
            }
        }
    } else {
        return Err(ApiError::bad_request(
            "Provide either 'priority' (-1000..=1000) or 'action' (bump, defer, reset)",
        ));
    }
    .ok_or_else(|| ApiError::not_found("File not found"))?;
    let _ = state.events.send(LiveEvent::FileUpdated {
        file_id: updated.id.clone(),
        library_id: updated.library_id.clone(),
    });
    state.workers.notify_work();
    Ok(Json(updated))
}

async fn get_file(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<MediaFile> {
    let file = state
        .db
        .get_file(&id)
        .await?
        .ok_or_else(|| ApiError::not_found("File not found"))?;
    Ok(Json(file))
}

async fn delete_file(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<serde_json::Value> {
    let _guard = state.workers.lock_state().await;
    let file = state
        .db
        .get_file(&id)
        .await?
        .ok_or_else(|| ApiError::not_found("File not found"))?;
    ensure_file_not_active(&state, &file).await?;
    if file.status == FileStatus::Staged {
        return Err(ApiError::conflict("Review the staged output first"));
    }
    if file.quarantined_path.is_some() {
        return Err(ApiError::conflict(
            "File is currently quarantined; restore it or permanently delete it from Quarantine instead",
        ));
    }

    let deleted = state.db.delete_file_if_idle(&id, &file.abs_path).await?;
    if !deleted {
        return Err(ApiError::conflict(
            "File is currently owned by an active worker; cancel the running job before deleting it",
        ));
    }
    Ok(Json(json!({ "deleted": true })))
}

async fn requeue_file(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<MediaFile> {
    let updated = {
        let _guard = state.workers.lock_state().await;
        let file = state
            .db
            .get_file(&id)
            .await?
            .ok_or_else(|| ApiError::not_found("File not found"))?;
        ensure_file_not_active(&state, &file).await?;
        if file.status == FileStatus::Staged {
            return Err(ApiError::conflict("Review the staged output first"));
        }
        if file.quarantined_path.is_some() {
            return Err(ApiError::conflict(
                "File is currently quarantined; restore it from Quarantine before requeuing",
            ));
        }

        if !state
            .db
            .update_file_status_if_idle(&file.id, FileStatus::Queued, None)
            .await?
        {
            return Err(ApiError::conflict("File is currently being processed"));
        }
        state.db.get_file(&file.id).await?.unwrap()
    };
    state.workers.notify_work();
    Ok(Json(updated))
}

async fn queue_health_check(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<MediaFile> {
    let updated = {
        let _guard = state.workers.lock_state().await;
        let file = state
            .db
            .get_file(&id)
            .await?
            .ok_or_else(|| ApiError::not_found("File not found"))?;
        ensure_file_not_active(&state, &file).await?;
        if file.quarantined_path.is_some() {
            return Err(ApiError::conflict(
                "File is currently quarantined; restore it from Quarantine before running a health check",
            ));
        }

        state
            .db
            .update_file_health(&file.id, HealthStatus::Queued, None)
            .await?;
        state.db.get_file(&file.id).await?.unwrap()
    };
    state.workers.notify_work();
    Ok(Json(updated))
}

async fn rescan_file(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<MediaFile> {
    refresh_file(&state, &id, false).await
}

async fn release_intake(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<MediaFile> {
    refresh_file(&state, &id, true).await
}

async fn refresh_file(state: &AppState, id: &str, release: bool) -> ApiResult<MediaFile> {
    let file = state
        .db
        .get_file(id)
        .await?
        .ok_or_else(|| ApiError::not_found("File not found"))?;
    if file.quarantined_path.is_some() {
        return Err(ApiError::conflict(
            "Restore quarantined media before rescanning",
        ));
    }
    let updated = state
        .watchers
        .rescan(&file, release)
        .await
        .map_err(|e| ApiError::conflict(e.to_string()))?;
    if release && updated.intake.is_some() {
        return Err(ApiError::conflict(
            "Source changed or is still hardlinked. Intake hold retained.",
        ));
    }
    Ok(Json(updated))
}

async fn file_staging_verdict(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<StagingVerdictRequest>,
) -> ApiResult<MediaFile> {
    let updated = state
        .workers
        .apply_staging_verdict(&id, req.approve)
        .await
        .map_err(ApiError::conflict)?;
    Ok(Json(updated))
}

async fn quarantine_file_handler(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    body: Option<Json<QuarantineFileRequest>>,
) -> ApiResult<MediaFile> {
    let reason = body.and_then(|Json(r)| r.reason);
    let updated = state
        .workers
        .quarantine_file(&id, reason.as_deref())
        .await?;
    Ok(Json(updated))
}

async fn restore_quarantined_file_handler(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<MediaFile> {
    let updated = state
        .workers
        .restore_quarantined_file(&id)
        .await?;
    Ok(Json(updated))
}

async fn delete_quarantined_file_handler(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<serde_json::Value> {
    state
        .workers
        .delete_quarantined_file_permanently(&id)
        .await?;
    Ok(Json(json!({ "deleted": true })))
}

async fn staged_selection(
    State(state): State<AppState>,
    Query(q): Query<FilesQueryParams>,
) -> ApiResult<Vec<serde_json::Value>> {
    Ok(Json(state.db.staged_selection(file_query(q)?).await?))
}

async fn staging_preview(
    State(state): State<AppState>,
    Json(versions): Json<HashMap<String, String>>,
) -> ApiResult<HashMap<String, serde_json::Value>> {
    if versions.is_empty() || versions.len() > 200 {
        return Err(ApiError::bad_request("Select between 1 and 200 staged outputs"));
    }
    let details = state.db.staged_subtitle_preview(&versions).await?;
    if details.len() != versions.len() {
        return Err(ApiError::conflict("Staged outputs changed. Refresh the selection before approval."));
    }
    Ok(Json(details))
}

async fn staging_capacity(
    State(state): State<AppState>,
) -> ApiResult<Vec<helm_worker::capacity::CacheCapacity>> {
    Ok(Json(state.workers.staging_capacity().await?))
}

async fn review_staged_batch(
    state: &AppState,
    req: BulkFileActionRequest,
    decision: StagingDecision,
) -> ApiResult<serde_json::Value> {
    if req.file_ids.is_empty() || req.file_ids.len() > 200 {
        return Err(ApiError::bad_request(
            "Select between 1 and 200 staged outputs",
        ));
    }

    // Capture the selection before any slow approvals. A file can be re-staged under
    // the same ID while earlier decisions are running.
    let mut seen = HashSet::new();
    let mut selected = Vec::new();
    for id in req.file_ids {
        if !seen.insert(id.clone()) {
            continue;
        }
        let expected = match &req.expected_staged_at {
            Some(versions) => versions.get(&id).cloned(),
            None => state
                .db
                .get_file(&id)
                .await?
                .filter(|f| f.status == FileStatus::Staged)
                .and_then(|f| f.staged_at),
        };
        selected.push((id, expected));
    }

    let mut affected = 0;
    let mut results = Vec::new();
    for (id, expected) in selected {
        let outcome = match expected {
            Some(version) => {
                state
                    .workers
                    .review_staged(&id, decision, Some(&version))
                    .await
            }
            None => Err(anyhow::anyhow!("No staged output selected for this file")),
        };
        match outcome {
            Ok(file) => {
                affected += 1;
                results.push(json!({
                    "fileId": id, "ok": true, "status": file.status,
                    "cleanupPending": file.status != FileStatus::Staged && file.staged_cache_path.is_some(),
                }));
            }
            Err(err) => results.push(json!({"fileId": id, "ok": false, "error": err.to_string()})),
        }
    }
    Ok(Json(json!({ "affected": affected, "results": results })))
}

async fn bulk_file_action(
    State(state): State<AppState>,
    Json(req): Json<BulkFileActionRequest>,
) -> ApiResult<serde_json::Value> {
    let decision = match req.action.as_str() {
        "reviewed" => Some(StagingDecision::Reviewed),
        "requeue_staged" => Some(StagingDecision::Requeue),
        "approve" => Some(StagingDecision::Approve),
        "reject" => Some(StagingDecision::Reject),
        "fail" => Some(StagingDecision::Fail),
        _ => None,
    };
    if let Some(decision) = decision {
        return review_staged_batch(&state, req, decision).await;
    }

    if matches!(
        req.action.as_str(),
        "bump_priority" | "defer_priority" | "reset_priority"
    ) {
        let delta_or_reset = match req.action.as_str() {
            "bump_priority" => Some(100),
            "defer_priority" => Some(-100),
            _ => None,
        };
        let affected = state
            .db
            .bulk_update_file_queue_priority(&req.file_ids, delta_or_reset)
            .await?;
        state.workers.notify_work();
        return Ok(Json(json!({
            "affected": affected,
            "skippedActive": 0,
            "skippedStaged": 0,
        })));
    }

    let valid_action = matches!(
        req.action.as_str(),
        "requeue" | "skip" | "hold" | "health_check" | "skip_health" | "delete"
    );
    if !valid_action {
        return Err(ApiError::bad_request(format!(
            "Unknown bulk action: {}",
            req.action
        )));
    }

    let (affected, active_count, staged_count) = {
        let _guard = state.workers.lock_state().await;

        let mut active_count = 0usize;
        let mut staged_count = 0usize;
        let mut eligible = Vec::with_capacity(req.file_ids.len());
        for id in &req.file_ids {
            if let Some(f) = state.db.get_file(id).await? {
                if f.status == FileStatus::Processing
                    || state.workers.is_file_active(id).await
                    || f.quarantined_path.is_some()
                {
                    active_count += 1;
                } else if f.status == FileStatus::Staged && req.action != "health_check" {
                    staged_count += 1;
                } else {
                    eligible.push((id.clone(), f.abs_path));
                }
            }
        }

        if staged_count > 0 && eligible.is_empty() {
            return Err(ApiError::conflict(
                "Review staged outputs before changing file status or removing records",
            ));
        }
        if active_count > 0 && eligible.is_empty() {
            return Err(ApiError::conflict(format!(
                "All {active_count} selected file(s) are busy or quarantined"
            )));
        }

        let mut affected = 0usize;
        for (id, path) in &eligible {
            match req.action.as_str() {
                "requeue" => {
                    if state
                        .db
                        .update_file_status_if_idle(id, FileStatus::Queued, None)
                        .await?
                    {
                        affected += 1;
                    }
                }
                "skip" => {
                    if state
                        .db
                        .update_file_status_if_idle(id, FileStatus::Skipped, None)
                        .await?
                    {
                        affected += 1;
                    }
                }
                "hold" => {
                    if state
                        .db
                        .update_file_status_if_idle(id, FileStatus::Hold, None)
                        .await?
                    {
                        affected += 1;
                    }
                }
                "skip_health" => {
                    if state.db.skip_pending_health(id).await? {
                        affected += 1;
                    }
                }
                "health_check" => {
                    state
                        .db
                        .update_file_health(id, HealthStatus::Queued, None)
                        .await?;
                    affected += 1;
                }
                "delete" => {
                    if state.db.delete_file_if_idle(id, path).await? {
                        affected += 1;
                    }
                }
                _ => unreachable!(),
            }
        }
        (affected, active_count, staged_count)
    };
    state.workers.notify_work();
    Ok(Json(json!({
        "affected": affected,
        "skippedActive": active_count,
        "skippedStaged": staged_count,
    })))
}

// Jobs
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct JobsQueryParams {
    #[serde(default = "default_job_limit")]
    limit: i64,
    #[serde(default)]
    offset: i64,
    status: Option<String>,
    file_id: Option<String>,
    library_id: Option<String>,
    job_type: Option<String>,
    node_id: Option<String>,
}

fn default_job_limit() -> i64 {
    100
}

async fn list_jobs(
    State(state): State<AppState>,
    Query(q): Query<JobsQueryParams>,
) -> Result<Response, ApiError> {
    let (jobs, total) = state
        .db
        .list_jobs_filtered(&helm_db::JobListFilter {
            limit: q.limit,
            offset: q.offset,
            status: q.status,
            file_id: q.file_id,
            library_id: q.library_id,
            job_type: q.job_type,
            node_id: q.node_id,
            include_hidden: false,
        })
        .await?;
    let mut resp = Json(jobs).into_response();
    if let Ok(val) = axum::http::HeaderValue::from_str(&total.to_string()) {
        resp.headers_mut().insert("X-Total-Count", val);
    }
    Ok(resp)
}

async fn get_job(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Job> {
    let job = state
        .db
        .get_job(&id)
        .await?
        .ok_or_else(|| ApiError::not_found("Job not found"))?;
    Ok(Json(job))
}

async fn get_job_log(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<serde_json::Value> {
    // Strictly validate job ID as UUID and confirm the job record exists in SQLite
    let parsed_id = Uuid::parse_str(&id)
        .map_err(|_| ApiError::bad_request("Invalid job ID format; expected UUID"))?;
    let canonical_id = parsed_id.to_string();

    let job = state
        .db
        .get_job(&canonical_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Job not found"))?;

    let reports_dir = state.workers.reports_dir();
    let content = tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let mut text = Vec::new();
        if job.report_path.is_some() {
            if let Ok(file) = report_search::open_report(&reports_dir, &canonical_id) {
                let len = file.metadata()?.len();
                file.take(len).read_to_end(&mut text)?;
            }
        }
        Ok::<_, std::io::Error>(
            String::from_utf8(text)
                .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()),
        )
    })
    .await
    .map_err(anyhow::Error::from)??;

    Ok(Json(json!({ "jobId": parsed_id, "log": content })))
}

async fn cancel_job(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<serde_json::Value> {
    let signalled = state.workers.cancel_job(&id).await;
    Ok(Json(json!({ "cancelled": signalled })))
}

// Flows & Blocks
async fn list_blocks() -> ApiResult<Vec<BlockDefinition>> {
    Ok(Json(builtin_blocks()))
}

async fn list_flows(State(state): State<AppState>) -> ApiResult<Vec<FlowRecord>> {
    Ok(Json(state.db.list_flows().await?))
}

async fn get_flow(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<FlowRecord> {
    let flow = state
        .db
        .get_flow(&id)
        .await?
        .ok_or_else(|| ApiError::not_found("Flow not found"))?;
    Ok(Json(flow))
}

async fn create_flow(
    State(state): State<AppState>,
    Json(req): Json<CreateFlowRequest>,
) -> ApiResult<FlowRecord> {
    let _guard = state.workers.lock_state().await;
    insert_flow(&state, req).await
}

async fn insert_flow(state: &AppState, req: CreateFlowRequest) -> ApiResult<FlowRecord> {
    if req.name.trim().is_empty() {
        return Err(ApiError::bad_request("Flow name is required"));
    }
    if let Err(msg) = validate_flow_graph(&req.graph) {
        return Err(ApiError::bad_request(msg));
    }
    if !referenced_sub_flow_ids(&req.graph).is_empty() {
        let all_flows: HashMap<String, FlowRecord> = state
            .db
            .list_flows()
            .await?
            .into_iter()
            .map(|f| (f.id.clone(), f))
            .collect();
        if let Err(msg) = validate_flow_references(None, &req.graph, &all_flows) {
            return Err(ApiError::bad_request(msg));
        }
    }
    Ok(Json(state.db.create_flow(req).await?))
}

async fn update_flow(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<UpdateFlowRequest>,
) -> ApiResult<FlowRecord> {
    if let Some(graph) = &req.graph {
        if let Err(msg) = validate_flow_graph(graph) {
            return Err(ApiError::bad_request(msg));
        }
    }
    let _guard = state.workers.lock_state().await;
    if let Some(graph) = &req.graph {
        let all_flows: HashMap<String, FlowRecord> = state
            .db
            .list_flows()
            .await?
            .into_iter()
            .map(|f| (f.id.clone(), f))
            .collect();
        if let Err(msg) = validate_flow_references(Some(&id), graph, &all_flows) {
            return Err(ApiError::bad_request(msg));
        }
    }
    let flow = state
        .db
        .update_flow(&id, req)
        .await
        .map_err(|err| if err.is::<helm_db::FlowEditConflict>() {
            ApiError::conflict(err)
        } else {
            ApiError::from(err)
        })?
        .ok_or_else(|| ApiError::not_found("Flow not found"))?;
    Ok(Json(flow))
}

async fn delete_flow(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<serde_json::Value> {
    let _guard = state.workers.lock_state().await;
    let refs = state.db.count_libraries_using_flow(&id).await?;
    if refs > 0 {
        return Err(ApiError::conflict(format!(
            "Cannot delete flow while {refs} library(ies) still reference it; unassign it first"
        )));
    }
    let referencing_flows: Vec<String> = state
        .db
        .list_flows()
        .await?
        .into_iter()
        .filter(|f| f.id != id && referenced_sub_flow_ids(&f.graph).iter().any(|rid| rid == &id))
        .map(|f| f.name)
        .collect();
    if !referencing_flows.is_empty() {
        return Err(ApiError::conflict(format!(
            "Cannot delete flow while referenced as a sub-flow by: {}",
            referencing_flows.join(", ")
        )));
    }
    let deleted = state.db.delete_flow(&id).await?;
    if !deleted {
        return Err(ApiError::not_found("Flow not found"));
    }
    Ok(Json(json!({ "deleted": true })))
}

fn find_installed_starter_flow<'a>(
    flows: &'a [FlowRecord],
    tpl: &helm_flow::StarterFlowTemplate,
) -> Option<&'a FlowRecord> {
    flows
        .iter()
        .find(|f| f.template_key.as_deref() == Some(tpl.key))
        .or_else(|| {
            flows.iter().find(|f| {
                f.is_template
                    && f.template_key.is_none()
                    && f.name.eq_ignore_ascii_case(&tpl.request.name)
            })
        })
}

async fn list_flow_templates(
    State(state): State<AppState>,
) -> ApiResult<Vec<FlowTemplateStatus>> {
    let existing = state.db.list_flows().await?;
    let statuses = starter_flow_templates()
        .into_iter()
        .map(|tpl| {
            let found = find_installed_starter_flow(&existing, &tpl);
            let modified = found
                .map(|f| {
                    f.name != tpl.request.name
                        || f.description != tpl.request.description
                        || serde_json::to_value(&f.graph).ok()
                            != serde_json::to_value(&tpl.request.graph).ok()
                })
                .unwrap_or(false);
            FlowTemplateStatus {
                key: tpl.key.to_string(),
                name: tpl.request.name,
                description: tpl.request.description,
                node_count: tpl.request.graph.nodes.len(),
                installed: found.is_some(),
                installed_flow_id: found.map(|f| f.id.clone()),
                installed_flow_name: found.map(|f| f.name.clone()),
                modified,
            }
        })
        .collect();
    Ok(Json(statuses))
}

async fn install_missing_flow_templates(
    State(state): State<AppState>,
    body: Option<Json<InstallFlowTemplatesRequest>>,
) -> ApiResult<InstallFlowTemplatesResponse> {
    let catalog = starter_flow_templates();
    let requested_keys: Option<HashSet<String>> = body
        .and_then(|Json(r)| r.keys)
        .filter(|ks| !ks.is_empty())
        .map(|ks| ks.into_iter().map(|k| k.trim().to_string()).collect());

    if let Some(ref keys) = requested_keys {
        let valid: HashSet<&str> = catalog.iter().map(|t| t.key).collect();
        for k in keys {
            if !valid.contains(k.as_str()) {
                return Err(ApiError::bad_request(format!(
                    "Unknown starter flow template key '{k}'"
                )));
            }
        }
    }

    let _guard = state.workers.lock_state().await;
    let existing = state.db.list_flows().await?;
    let mut used_names_lower: HashSet<String> = existing
        .iter()
        .map(|f| f.name.trim().to_ascii_lowercase())
        .collect();

    let mut installed = Vec::new();
    let mut skipped_keys = Vec::new();
    for tpl in catalog {
        if let Some(ref wanted) = requested_keys {
            if !wanted.contains(tpl.key) {
                continue;
            }
        }
        if find_installed_starter_flow(&existing, &tpl).is_some() {
            skipped_keys.push(tpl.key.to_string());
            continue;
        }
        let mut req = tpl.request;
        req.name = pick_unique_flow_name(&req.name, &mut used_names_lower);
        req.is_template = true;
        let rec = state
            .db
            .create_flow_with_options(
                req,
                Some(tpl.key.to_string()),
                "Installed starter template",
            )
            .await?;
        installed.push(rec);
    }

    Ok(Json(InstallFlowTemplatesResponse {
        installed,
        skipped_keys,
    }))
}

async fn list_flow_revisions(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Vec<ConfigRevisionRecord>> {
    let revs = state
        .db
        .list_config_revisions(ConfigEntityType::Flow, &id, 50)
        .await?;
    if revs.is_empty() && state.db.get_flow(&id).await?.is_none() {
        return Err(ApiError::not_found("Flow not found"));
    }
    Ok(Json(revs))
}

async fn restore_flow_revision(
    State(state): State<AppState>,
    AxumPath((id, revision)): AxumPath<(String, i64)>,
) -> ApiResult<FlowRecord> {
    let _guard = state.workers.lock_state().await;
    if state.db.get_flow(&id).await?.is_none() {
        return Err(ApiError::not_found("Flow not found"));
    }
    let rev = state
        .db
        .get_config_revision(ConfigEntityType::Flow, &id, revision)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("Flow revision #{revision} not found")))?;
    let snapshot: FlowRecord = serde_json::from_value(rev.snapshot).map_err(|e| {
        ApiError::bad_request(format!(
            "Stored flow revision #{revision} snapshot is incompatible: {e}"
        ))
    })?;
    if snapshot.name.trim().is_empty() {
        return Err(ApiError::bad_request("Restored flow name cannot be empty"));
    }
    if let Err(msg) = validate_flow_graph(&snapshot.graph) {
        return Err(ApiError::bad_request(format!(
            "Cannot restore flow revision #{revision}: {msg}"
        )));
    }
    let all_flows: HashMap<String, FlowRecord> = state
        .db
        .list_flows()
        .await?
        .into_iter()
        .map(|f| (f.id.clone(), f))
        .collect();
    if let Err(msg) = validate_flow_references(Some(&id), &snapshot.graph, &all_flows) {
        return Err(ApiError::bad_request(format!(
            "Cannot restore flow revision #{revision}: {msg}"
        )));
    }
    let restored = state
        .db
        .restore_flow_snapshot(&id, &snapshot, revision)
        .await?
        .ok_or_else(|| ApiError::not_found("Flow not found"))?;
    Ok(Json(restored))
}

async fn simulate_flow_handler(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<SimulateFlowRequest>,
) -> ApiResult<FlowSimulationResult> {
    let mut all_flows: HashMap<String, FlowRecord> = state
        .db
        .list_flows()
        .await?
        .into_iter()
        .map(|f| (f.id.clone(), f))
        .collect();
    let graph = match req.graph {
        Some(g) => {
            if let Some(rec) = all_flows.get_mut(&id) {
                rec.graph = g.clone();
            }
            g
        }
        None => all_flows
            .get(&id)
            .ok_or_else(|| ApiError::not_found("Flow not found"))?
            .graph
            .clone(),
    };
    if let Err(msg) = validate_flow_graph(&graph) {
        return Err(ApiError::bad_request(msg));
    }
    if !referenced_sub_flow_ids(&graph).is_empty() {
        if let Err(msg) = validate_flow_references(Some(&id), &graph, &all_flows) {
            return Err(ApiError::bad_request(msg));
        }
    }
    let file = state
        .db
        .get_file(&req.file_id)
        .await?
        .ok_or_else(|| ApiError::not_found("File not found"))?;
    let lib = state.db.get_library(&file.library_id).await?;
    let cache_dir = lib
        .as_ref()
        .map(|l| l.cache_dir.clone())
        .unwrap_or_else(|| "/tmp/helm-cache".to_string());
    let lib_name = lib.as_ref().map(|l| l.name.as_str()).unwrap_or("");
    let lib_vars = lib
        .as_ref()
        .map(|l| l.variables.clone())
        .unwrap_or_default();
    let global_vars = state.db.get_global_variables().await.unwrap_or_default();
    let caps = state.workers.capabilities().await;
    let sim = simulate_flow_with_variables(
        &graph,
        &file,
        &file.library_id,
        lib_name,
        &cache_dir,
        &caps,
        &all_flows,
        &lib_vars,
        &global_vars,
    )
    .map_err(|e| ApiError::bad_request(e.to_string()))?;
    Ok(Json(sim))
}

fn collect_transitive_subflows(
    flow_id: &str,
    root_id: &str,
    all_flows: &HashMap<String, FlowRecord>,
    visited: &mut HashSet<String>,
    out: &mut Vec<ExportedFlow>,
) {
    let Some(flow) = all_flows.get(flow_id) else {
        return;
    };
    for child_id in referenced_sub_flow_ids(&flow.graph) {
        if child_id == root_id || !visited.insert(child_id.clone()) {
            continue;
        }
        collect_transitive_subflows(&child_id, root_id, all_flows, visited, out);
        if let Some(child) = all_flows.get(&child_id) {
            out.push(ExportedFlow {
                export_key: child.id.clone(),
                name: child.name.clone(),
                description: child.description.clone(),
                graph: child.graph.clone(),
            });
        }
    }
}

async fn export_flow_bundle(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<FlowBundle> {
    let all_flows: HashMap<String, FlowRecord> = state
        .db
        .list_flows()
        .await?
        .into_iter()
        .map(|f| (f.id.clone(), f))
        .collect();
    let primary = all_flows
        .get(&id)
        .ok_or_else(|| ApiError::not_found("Flow not found"))?;

    let mut visited = HashSet::new();
    visited.insert(primary.id.clone());
    let mut sub_flows = Vec::new();
    collect_transitive_subflows(&primary.id, &primary.id, &all_flows, &mut visited, &mut sub_flows);

    Ok(Json(FlowBundle {
        schema_version: BUNDLE_SCHEMA_VERSION,
        kind: FLOW_BUNDLE_KIND.to_string(),
        exported_at: Utc::now().to_rfc3339(),
        primary_flow: ExportedFlow {
            export_key: primary.id.clone(),
            name: primary.name.clone(),
            description: primary.description.clone(),
            graph: primary.graph.clone(),
        },
        sub_flows,
    }))
}

fn pick_unique_flow_name(base: &str, used_lower: &mut HashSet<String>) -> String {
    let trimmed = base.trim();
    if used_lower.insert(trimmed.to_ascii_lowercase()) {
        return trimmed.to_string();
    }
    let first = format!("{trimmed} (Imported)");
    if used_lower.insert(first.to_ascii_lowercase()) {
        return first;
    }
    for n in 2..=1000 {
        let cand = format!("{trimmed} (Imported {n})");
        if used_lower.insert(cand.to_ascii_lowercase()) {
            return cand;
        }
    }
    format!(
        "{trimmed} ({})",
        &Uuid::new_v4().simple().to_string()[..6]
    )
}

async fn import_flow_bundle(
    State(state): State<AppState>,
    Json(req): Json<ImportFlowBundleRequest>,
) -> ApiResult<ImportFlowBundleResponse> {
    let bundle = req.bundle;
    if bundle.schema_version != BUNDLE_SCHEMA_VERSION {
        return Err(ApiError::bad_request(format!(
            "Unsupported flow bundle schemaVersion '{}' (expected {})",
            bundle.schema_version, BUNDLE_SCHEMA_VERSION
        )));
    }
    if bundle.kind.trim() != FLOW_BUNDLE_KIND {
        return Err(ApiError::bad_request(format!(
            "Invalid bundle kind '{}' (expected '{}')",
            bundle.kind, FLOW_BUNDLE_KIND
        )));
    }

    // Check unique non-empty export keys and allocate fresh UUIDs for every bundled flow.
    let mut key_to_new_id: HashMap<String, String> = HashMap::new();
    let primary_key = bundle.primary_flow.export_key.trim().to_string();
    if primary_key.is_empty() {
        return Err(ApiError::bad_request(
            "primaryFlow.exportKey must be non-empty",
        ));
    }
    let primary_raw_name = req
        .name_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| bundle.primary_flow.name.trim())
        .to_string();
    if primary_raw_name.is_empty() {
        return Err(ApiError::bad_request("primaryFlow.name is required"));
    }
    let primary_new_id = Uuid::new_v4().to_string();
    key_to_new_id.insert(primary_key.clone(), primary_new_id.clone());

    let mut sub_entries: Vec<(String, ExportedFlow)> = Vec::with_capacity(bundle.sub_flows.len());
    for sf in bundle.sub_flows {
        let key = sf.export_key.trim().to_string();
        if key.is_empty() {
            return Err(ApiError::bad_request(
                "Every bundled sub-flow requires a non-empty exportKey",
            ));
        }
        if sf.name.trim().is_empty() {
            return Err(ApiError::bad_request(format!(
                "Bundled sub-flow '{key}' requires a non-empty name"
            )));
        }
        if key_to_new_id.contains_key(&key) {
            return Err(ApiError::bad_request(format!(
                "Duplicate exportKey '{key}' in flow bundle"
            )));
        }
        let new_id = Uuid::new_v4().to_string();
        key_to_new_id.insert(key, new_id.clone());
        sub_entries.push((new_id, sf));
    }

    // Rewrite sub_flow/retry_sub_flow references to newly allocated UUIDs and validate every graph.
    let mut primary_graph = bundle.primary_flow.graph;
    remap_sub_flow_ids(&mut primary_graph, &key_to_new_id);
    if let Err(msg) = validate_flow_graph(&primary_graph) {
        return Err(ApiError::bad_request(format!(
            "Invalid primary flow graph: {msg}"
        )));
    }
    for (_, sf) in &mut sub_entries {
        remap_sub_flow_ids(&mut sf.graph, &key_to_new_id);
        if let Err(msg) = validate_flow_graph(&sf.graph) {
            return Err(ApiError::bad_request(format!(
                "Invalid sub-flow '{}' graph: {msg}",
                sf.name
            )));
        }
    }

    let _guard = state.workers.lock_state().await;
    let existing_flows = state.db.list_flows().await?;
    let mut used_names_lower: HashSet<String> = existing_flows
        .iter()
        .map(|f| f.name.trim().to_ascii_lowercase())
        .collect();
    let mut combined_flows: HashMap<String, FlowRecord> = existing_flows
        .into_iter()
        .map(|f| (f.id.clone(), f))
        .collect();

    let now = Utc::now().to_rfc3339();
    let mut ordered_inserts: Vec<(String, CreateFlowRequest)> =
        Vec::with_capacity(sub_entries.len() + 1);

    for (new_id, sf) in sub_entries {
        let final_name = pick_unique_flow_name(&sf.name, &mut used_names_lower);
        let rec = FlowRecord {
            id: new_id.clone(),
            name: final_name.clone(),
            description: sf.description.clone(),
            version: 1,
            graph: sf.graph.clone(),
            is_template: false,
            template_key: None,
            created_at: now.clone(),
            updated_at: now.clone(),
        };
        combined_flows.insert(new_id.clone(), rec);
        ordered_inserts.push((
            new_id,
            CreateFlowRequest {
                name: final_name,
                description: sf.description,
                graph: sf.graph,
                is_template: false,
            },
        ));
    }

    let primary_final_name = pick_unique_flow_name(&primary_raw_name, &mut used_names_lower);
    let primary_candidate = FlowRecord {
        id: primary_new_id.clone(),
        name: primary_final_name.clone(),
        description: bundle.primary_flow.description.clone(),
        version: 1,
        graph: primary_graph.clone(),
        is_template: false,
        template_key: None,
        created_at: now.clone(),
        updated_at: now.clone(),
    };
    combined_flows.insert(primary_new_id.clone(), primary_candidate);
    ordered_inserts.push((
        primary_new_id.clone(),
        CreateFlowRequest {
            name: primary_final_name,
            description: bundle.primary_flow.description,
            graph: primary_graph,
            is_template: false,
        },
    ));

    // Validate cross-flow references, cycle freedom, and depth bounds across the entire bundle
    // against existing DB flows BEFORE persisting anything.
    for (id, req_item) in &ordered_inserts {
        if !referenced_sub_flow_ids(&req_item.graph).is_empty() {
            if let Err(msg) = validate_flow_references(Some(id), &req_item.graph, &combined_flows) {
                return Err(ApiError::bad_request(format!(
                    "Invalid sub-flow reference in '{}': {msg}",
                    req_item.name
                )));
            }
        }
    }

    // Check referenced external plugins and surface helpful warnings if any are not installed yet.
    let installed_plugins: HashSet<String> = state
        .db
        .list_plugins()
        .await?
        .into_iter()
        .map(|p| p.slug)
        .collect();
    let mut warned_slugs: HashSet<String> = HashSet::new();
    let mut warnings: Vec<String> = Vec::new();
    for (_, req_item) in &ordered_inserts {
        for slug in referenced_plugin_slugs(&req_item.graph) {
            if !installed_plugins.contains(&slug) && warned_slugs.insert(slug.clone()) {
                if find_registry_plugin(&slug).is_some() {
                    warnings.push(format!(
                        "Plugin '{slug}' is not installed yet (available in the Curated Plugin Registry)."
                    ));
                } else {
                    warnings.push(format!(
                        "Plugin '{slug}' is not installed on this Helm server yet."
                    ));
                }
            }
        }
    }

    let mut created = state.db.create_flows_transactional(ordered_inserts).await?;
    let primary_flow = created.pop().ok_or_else(|| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Transactional flow import returned no primary flow".to_string(),
        )
    })?;

    Ok(Json(ImportFlowBundleResponse {
        primary_flow,
        imported_sub_flows: created,
        warnings,
    }))
}

async fn list_profile_presets() -> ApiResult<Vec<CuratedProfilePreset>> {
    Ok(Json(curated_profile_presets()))
}

async fn validate_profile_bundle(
    Json(raw): Json<serde_json::Value>,
) -> ApiResult<ValidateProfileResponse> {
    let Some(obj) = raw.as_object() else {
        return Err(ApiError::bad_request(
            "Expected a JSON object containing a Helm profile bundle or TranscodeProfile",
        ));
    };

    let (mut profile, name, description) = if obj.contains_key("kind")
        || obj.contains_key("schemaVersion")
        || obj.contains_key("profile")
    {
        let bundle: ProfileBundle = serde_json::from_value(raw)
            .map_err(|e| ApiError::bad_request(format!("Invalid profile bundle JSON: {e}")))?;
        if bundle.schema_version != BUNDLE_SCHEMA_VERSION {
            return Err(ApiError::bad_request(format!(
                "Unsupported profile bundle schemaVersion '{}' (expected {})",
                bundle.schema_version, BUNDLE_SCHEMA_VERSION
            )));
        }
        if bundle.kind.trim() != PROFILE_BUNDLE_KIND {
            return Err(ApiError::bad_request(format!(
                "Invalid profile bundle kind '{}' (expected '{}')",
                bundle.kind, PROFILE_BUNDLE_KIND
            )));
        }
        (bundle.profile, bundle.name, bundle.description)
    } else {
        let profile: TranscodeProfile = serde_json::from_value(raw)
            .map_err(|e| ApiError::bad_request(format!("Invalid transcode profile JSON: {e}")))?;
        (profile, None, None)
    };

    profile.normalize();
    if let Err(msg) = profile.validate() {
        return Err(ApiError::bad_request(msg));
    }

    let mut warnings = Vec::new();
    if !profile.extra_args.is_empty()
        || !profile.input_args.is_empty()
        || !profile.audio_policy.extra_args.is_empty()
        || !profile.audio_policy.input_args.is_empty()
    {
        warnings.push(
            "Profile includes custom arguments; review them before enabling on production libraries."
                .to_string(),
        );
    }
    if profile.engine == MediaEngine::Mkvtoolnix && profile.target_codec != "copy" {
        warnings.push(
            "MKVToolNix always copies video streams; targetCodec is ignored for remuxing."
                .to_string(),
        );
    }

    Ok(Json(ValidateProfileResponse {
        profile,
        name,
        description,
        warnings,
    }))
}

// Automations & Global Variables
async fn get_global_variables(
    State(state): State<AppState>,
) -> ApiResult<GlobalVariablesPayload> {
    let variables = state.db.get_global_variables().await?;
    Ok(Json(GlobalVariablesPayload { variables }))
}

async fn put_global_variables(
    State(state): State<AppState>,
    Json(req): Json<GlobalVariablesPayload>,
) -> ApiResult<GlobalVariablesPayload> {
    let variables = state.db.set_global_variables(req.variables).await?;
    Ok(Json(GlobalVariablesPayload { variables }))
}

#[derive(Debug, Deserialize)]
struct RunsQuery {
    limit: Option<i64>,
}

async fn list_automations(State(state): State<AppState>) -> ApiResult<Vec<AutomationRecord>> {
    Ok(Json(state.db.list_automations().await?))
}

async fn list_all_automation_runs(
    State(state): State<AppState>,
    Query(q): Query<RunsQuery>,
) -> ApiResult<Vec<AutomationRunRecord>> {
    Ok(Json(
        state
            .db
            .list_automation_runs(None, q.limit.unwrap_or(50))
            .await?,
    ))
}

async fn list_automation_runs_by_id(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<RunsQuery>,
) -> ApiResult<Vec<AutomationRunRecord>> {
    Ok(Json(
        state
            .db
            .list_automation_runs(Some(&id), q.limit.unwrap_or(50))
            .await?,
    ))
}

async fn create_automation(
    State(state): State<AppState>,
    Json(req): Json<CreateAutomationRequest>,
) -> ApiResult<AutomationRecord> {
    if req.name.trim().is_empty() {
        return Err(ApiError::bad_request("Automation name is required"));
    }
    if let Err(msg) = validate_automation_request(
        &req.trigger_type,
        &req.trigger_config,
        &req.action_type,
        req.target_library_id.as_deref(),
        &req.target_library_ids,
        req.flow_id.as_deref(),
        &req.action_config,
    ) {
        return Err(ApiError::bad_request(msg));
    }
    if req.action_type == "run_flow" {
        if let Some(fid) = req.flow_id.as_deref() {
            if state.db.get_flow(fid).await?.is_none() {
                return Err(ApiError::bad_request(format!(
                    "Target flow '{fid}' does not exist"
                )));
            }
        }
    }
    Ok(Json(state.db.create_automation(req).await?))
}

async fn update_automation(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<UpdateAutomationRequest>,
) -> ApiResult<AutomationRecord> {
    let existing = state
        .db
        .get_automation(&id)
        .await?
        .ok_or_else(|| ApiError::not_found("Automation not found"))?;
    if req.name.as_ref().is_some_and(|name| name.trim().is_empty()) {
        return Err(ApiError::bad_request("Automation name is required"));
    }
    let next_trigger = req.trigger_type.as_deref().unwrap_or(&existing.trigger_type);
    let next_trigger_cfg = req
        .trigger_config
        .as_ref()
        .unwrap_or(&existing.trigger_config);
    let next_action = req.action_type.as_deref().unwrap_or(&existing.action_type);
    let next_lib: Option<&str> = match &req.target_library_id {
        Some(opt) => opt.as_deref(),
        None if req.target_library_ids.is_some() => None,
        None => existing.target_library_id.as_deref(),
    };
    let next_libs: Vec<String> = match &req.target_library_ids {
        Some(v) => v.clone(),
        None => {
            if req.target_library_id.is_some() {
                next_lib.map(|s| vec![s.to_string()]).unwrap_or_default()
            } else {
                existing.target_library_ids.clone()
            }
        }
    };
    let next_flow: Option<&str> = match &req.flow_id {
        Some(opt) => opt.as_deref(),
        None => existing.flow_id.as_deref(),
    };
    let next_cfg = req.action_config.as_ref().unwrap_or(&existing.action_config);
    if let Err(msg) = validate_automation_request(
        next_trigger,
        next_trigger_cfg,
        next_action,
        next_lib,
        &next_libs,
        next_flow,
        next_cfg,
    ) {
        return Err(ApiError::bad_request(msg));
    }
    if next_action == "run_flow" {
        if let Some(fid) = next_flow {
            if state.db.get_flow(fid).await?.is_none() {
                return Err(ApiError::bad_request(format!(
                    "Target flow '{fid}' does not exist"
                )));
            }
        }
    }
    let updated = state
        .db
        .update_automation(&id, req)
        .await?
        .ok_or_else(|| ApiError::not_found("Automation not found"))?;
    Ok(Json(updated))
}

async fn delete_automation(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<serde_json::Value> {
    let deleted = state.db.delete_automation(&id).await?;
    if !deleted {
        if state.db.get_automation(&id).await?.is_some() {
            return Err(ApiError::conflict("Cannot delete an automation while a run is active"));
        }
        return Err(ApiError::not_found("Automation not found"));
    }
    Ok(Json(json!({ "deleted": true })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RunTargets {
    library_id: Option<String>,
    node_id: Option<String>,
}

async fn run_automation_now(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(target): Query<RunTargets>,
    body: axum::body::Bytes,
) -> ApiResult<serde_json::Value> {
    let mut auto = state
        .db
        .get_automation(&id)
        .await?
        .ok_or_else(|| ApiError::not_found("Automation not found"))?;
    // Reject malformed bodies and null targets rather than accidentally widening a run.
    let launch: automation_controls::Launch = if body.is_empty() {
        Default::default()
    } else {
        let value: serde_json::Value = serde_json::from_slice(&body)
            .map_err(|e| ApiError::bad_request(format!("Invalid launch JSON: {e}")))?;
        if !value.as_object().is_some_and(|o| o.values().all(|v| !v.is_null())) {
            return Err(ApiError::bad_request("Provide a JSON object with non-null launch options"));
        }
        serde_json::from_value(value).map_err(|e| ApiError::bad_request(e.to_string()))?
    };
    launch.apply(&state, &mut auto, target).await?;
    let (run, message) = execute_automation(&state, &auto, "api")
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    Ok(Json(json!({
        "ok": run.status != "error",
        "message": message,
        "run": run,
    })))
}

// Nodes & Enrollment Tokens

async fn list_nodes(State(state): State<AppState>) -> ApiResult<Vec<NodeRecord>> {
    Ok(Json(state.db.list_nodes().await?))
}

async fn update_node(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(mut req): Json<UpdateNodeRequest>,
) -> ApiResult<NodeRecord> {
    if let Some(ref sched) = req.schedule {
        if sched.len() != 168 {
            return Err(ApiError::bad_request(
                "Node schedule must contain exactly 168 hourly booleans (7 days x 24 hours)",
            ));
        }
    }
    if let Some(ref mut hc) = req.health_check_config {
        if let Err(msg) = hc.validate_and_normalize() {
            return Err(ApiError::bad_request(msg));
        }
    }
    if let Some(hours) = req
        .worker_limits
        .as_ref()
        .and_then(|patch| patch.hourly_slots.as_ref())
    {
        if !hours.is_empty() && hours.len() != 168 {
            return Err(ApiError::bad_request(
                "hourlySlots must contain 168 hours or be empty",
            ));
        }
        if hours.iter().any(|h| {
            [
                h.transcode_cpu,
                h.transcode_gpu,
                h.health_check,
                h.health_check_gpu,
            ]
            .into_iter()
            .flatten()
            .any(|n| n > 32)
        }) {
            return Err(ApiError::bad_request(
                "Hourly worker counts must be between 0 and 32",
            ));
        }
    }
    if req.worker_limits.as_ref().and_then(|v| v.awake_grace_secs).is_some_and(|n| n>86400) {
        return Err(ApiError::bad_request("Sleep grace must be 0 to 86400 seconds"));
    }
    // Serialize read-modify-write patches and delivery with registration and dispatch.
    let _guard = state.workers.lock_state().await;
    let node = state
        .db
        .update_node(&id, req)
        .await?
        .ok_or_else(|| ApiError::not_found("Node not found"))?;
    state.workers.push_node_config_update(&node).await;
    state.workers.notify_work();
    Ok(Json(node))
}

async fn delete_node(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<serde_json::Value> {
    if id == helm_worker::EMBEDDED_NODE_ID {
        return Err(ApiError::bad_request(
            "Cannot delete the embedded local node",
        ));
    }
    if state.workers.is_remote_node_connected(&id).await {
        return Err(ApiError::conflict(
            "Cannot remove a node while it is online; stop the remote agent first",
        ));
    }
    let deleted = state.db.delete_node(&id).await?;
    if !deleted {
        return Err(ApiError::not_found("Node not found"));
    }
    Ok(Json(json!({ "deleted": true })))
}

async fn redetect_node(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<NodeCapabilities> {
    let caps = state
        .workers
        .redetect_node_capabilities(&id)
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    Ok(Json(caps))
}

async fn test_node_mappings(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<TestPathMappingsRequest>,
) -> ApiResult<TestPathMappingsResponse> {
    let res = state
        .workers
        .test_node_path_mappings(&id, req.server_paths)
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    Ok(Json(res))
}

async fn list_enrollment_tokens(
    State(state): State<AppState>,
) -> ApiResult<Vec<EnrollmentTokenRecord>> {
    Ok(Json(state.db.list_enrollment_tokens().await?))
}

async fn create_enrollment_token(
    State(state): State<AppState>,
    Json(req): Json<CreateEnrollmentTokenRequest>,
) -> ApiResult<CreateEnrollmentTokenResponse> {
    Ok(Json(state.db.create_enrollment_token(req).await?))
}

async fn revoke_enrollment_token(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<serde_json::Value> {
    let ok = state.db.revoke_enrollment_token(&id).await?;
    if !ok {
        return Err(ApiError::not_found("Enrollment token not found"));
    }
    Ok(Json(json!({ "revoked": true })))
}

async fn delete_enrollment_token(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<serde_json::Value> {
    let ok = state.db.delete_enrollment_token(&id).await?;
    if !ok {
        return Err(ApiError::not_found("Enrollment token not found"));
    }
    Ok(Json(json!({ "deleted": true })))
}

// System
async fn get_capabilities(State(state): State<AppState>) -> ApiResult<NodeCapabilities> {
    Ok(Json(state.workers.capabilities().await))
}

fn filter_public_settings(
    mut map: serde_json::Map<String, serde_json::Value>,
) -> serde_json::Map<String, serde_json::Value> {
    // Never expose secret-bearing auth, MCP, or remote server settings via the generic settings endpoint.
    map.remove("oidc_config");
    map.remove("plugin_repository_v1");
    map.remove("sso_providers");
    map.remove("auth_signing_secret_digest");
    map.remove(mcp::MCP_SETTINGS_KEY);
    map.remove(servers::REMOTE_SERVERS_SETTING_KEY);
    map.remove(onboarding::ONBOARDING_SETTING_KEY);
    map
}

async fn get_settings(
    State(state): State<AppState>,
) -> ApiResult<serde_json::Map<String, serde_json::Value>> {
    Ok(Json(filter_public_settings(
        state.db.list_settings().await?,
    )))
}

async fn put_settings(
    State(state): State<AppState>,
    Json(mut body): Json<serde_json::Map<String, serde_json::Value>>,
) -> ApiResult<serde_json::Map<String, serde_json::Value>> {
    let mut notify_workers = false;
    if body.get("media_priority").is_some_and(|v| !matches!(v.as_u64(), Some(0..=2))) {
        return Err(ApiError::bad_request("media_priority must be 0, 1 or 2"));
    }
    if body.get("worker_stall_secs").is_some_and(|v| !matches!(v.as_u64(), Some(0 | 60..=86400))) {
        return Err(ApiError::bad_request("worker_stall_secs must be 0 (disabled) or 60 to 86400"));
    }
    for key in ["use_node_priority", "alternate_libraries", "use_file_priority"] {
        if let Some(value) = body.get(key) {
            if !value.is_boolean() {
                return Err(ApiError::bad_request(format!("{key} must be a boolean")));
            }
            notify_workers = true;
        }
    }
    if let Some(value) = body.get("queue_priority") {
        if !matches!(value.as_str(), Some("balanced" | "transcode" | "health_check")) {
            return Err(ApiError::bad_request("queue_priority must be balanced, transcode or health_check"));
        }
        notify_workers = true;
    }
    if body.get("dispatch_paused").is_some_and(|value| !value.is_boolean()) {
        return Err(ApiError::bad_request("dispatch_paused must be a boolean"));
    }
    if let Some(limit) = body.get("max_pending_outputs") {
        if !limit.as_u64().is_some_and(|n| n <= 1_000_000) {
            return Err(ApiError::bad_request("max_pending_outputs must be an integer from 0 to 1000000"));
        }
        notify_workers = true;
    }
    if body.get("keep_failed_outputs").is_some_and(|value| !value.is_boolean()) {
        return Err(ApiError::bad_request("keep_failed_outputs must be a boolean"));
    }
    if let Some(theme) = body.get("ui_theme") {
        if !matches!(theme.as_str(), Some("dark" | "light")) {
            return Err(ApiError::bad_request("ui_theme must be 'dark' or 'light'"));
        }
    }
    if let Some(lang) = body.get("ui_language") {
        if !matches!(
            lang.as_str(),
            Some("en" | "es" | "fr" | "de" | "pt" | "it" | "nl" | "ja" | "zh")
        ) {
            return Err(ApiError::bad_request(
                "ui_language must be one of en, es, fr, de, pt, it, nl, ja, zh",
            ));
        }
    }
    if body.contains_key("auth_enabled") {
        return Err(ApiError::bad_request("Use the authentication mode endpoint"));
    }
    if body.contains_key("oidc_config") || body.contains_key("sso_providers") {
        return Err(ApiError::bad_request(
            "SSO/OIDC configuration must be managed via /api/v1/auth/sso or /api/v1/auth/oidc/config",
        ));
    }
    if body.contains_key("auth_signing_secret_digest") {
        return Err(ApiError::bad_request(
            "Internal authentication signing state is managed automatically by Helm",
        ));
    }
    if body.contains_key(mcp::MCP_SETTINGS_KEY) {
        return Err(ApiError::bad_request(
            "MCP settings must be managed via /api/v1/mcp/settings",
        ));
    }
    if body.contains_key(servers::REMOTE_SERVERS_SETTING_KEY) {
        return Err(ApiError::bad_request(
            "Remote Helm server connections must be managed via /api/v1/servers",
        ));
    }
    if body.contains_key(onboarding::ONBOARDING_SETTING_KEY) {
        return Err(ApiError::bad_request(
            "Onboarding state must be managed via /api/v1/system/onboarding",
        ));
    }
    if let Some(raw_order) = body.get("queue_order") {
        let Some(s) = raw_order.as_str() else {
            return Err(ApiError::bad_request(
                "Setting 'queue_order' must be a string",
            ));
        };
        let parsed = QueueOrder::from_str_strict(s).map_err(ApiError::bad_request)?;
        body.insert("queue_order".to_string(), json!(parsed.as_str()));
        notify_workers = true;
    }
    if body.contains_key("library_stats_baselines") || body.contains_key("plugin_repository_v1") || body.contains_key("backup_schedule_state") || body.contains_key("starter_templates_seeded") {
        return Err(ApiError::bad_request(
            "Internal system state settings are managed automatically by Helm",
        ));
    }
    let pending_backup_schedule = if let Some(raw_sched) = body.remove("backup_schedule") {
        let parsed: BackupScheduleConfig = serde_json::from_value(raw_sched)
            .map_err(|e| ApiError::bad_request(format!("Invalid backup_schedule: {e}")))?;
        if let Err(msg) = parsed.validate() {
            return Err(ApiError::bad_request(msg));
        }
        Some(parsed)
    } else {
        None
    };
    if let Some(paused) = body.remove("dispatch_paused") {
        // Acknowledge the pause only after any claim already in progress has finished.
        let _guard = state.workers.lock_state().await;
        state.db.set_setting("dispatch_paused", &paused).await?;
        notify_workers = true;
    }
    if let Some(priority) = body.remove("media_priority") {
        let _guard = state.workers.lock_state().await;
        state.db.set_setting("media_priority", &priority).await?;
        helm_media::process_priority::set_media_priority(priority.as_u64().unwrap_or(0) as u8);
        for node in state.db.list_nodes().await? {
            state.workers.push_node_config_update(&node).await;
        }
    }
    for (k, v) in body {
        state.db.set_setting(&k, &v).await?;
    }
    if let Some(sched) = pending_backup_schedule {
        phase4_routes::save_backup_schedule_config(&state, &sched).await?;
    }
    if notify_workers {
        state.workers.notify_work();
    }
    Ok(Json(filter_public_settings(
        state.db.list_settings().await?,
    )))
}

// Filesystem browser
#[derive(Deserialize, Default)]
struct FsListParams {
    path: Option<String>,
}

async fn list_directory(Query(q): Query<FsListParams>) -> ApiResult<DirectoryListing> {
    let raw = q.path.unwrap_or_default();
    let target = if raw.trim().is_empty() {
        #[cfg(windows)]
        {
            PathBuf::from("C:\\")
        }
        #[cfg(not(windows))]
        {
            PathBuf::from("/")
        }
    } else {
        PathBuf::from(raw.trim())
    };

    let mut read_dir = fs::read_dir(&target)
        .await
        .map_err(|e| ApiError::bad_request(format!("Cannot read {}: {e}", target.display())))?;

    let mut entries = Vec::new();
    while let Ok(Some(entry)) = read_dir.next_entry().await {
        let Ok(ft) = entry.file_type().await else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        entries.push(DirectoryEntry {
            name,
            path: entry.path().to_string_lossy().to_string(),
            is_dir: true,
        });
    }
    entries.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));

    let parent = target
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .filter(|p| !p.is_empty());

    Ok(Json(DirectoryListing {
        path: target.to_string_lossy().to_string(),
        parent,
        entries,
    }))
}

#[derive(Debug, PartialEq, Eq)]
enum WebAssetResolution {
    File(PathBuf),
    SpaFallback(PathBuf),
    Forbidden,
}

/// Strictly resolve a request URI path within `web_dir`, rejecting absolute paths, parent-dir
/// traversal, backslashes, null bytes, and symlinks escaping `web_dir`.
fn resolve_safe_web_asset(web_dir: &Path, uri_path: &str) -> WebAssetResolution {
    if uri_path.contains('\0') || uri_path.contains('\\') {
        return WebAssetResolution::Forbidden;
    }

    let Ok(canon_root) = std::fs::canonicalize(web_dir) else {
        return WebAssetResolution::Forbidden;
    };

    let stripped = uri_path.strip_prefix('/').unwrap_or(uri_path);
    // Reject extra leading slashes like `//etc/passwd`
    if stripped.starts_with('/') {
        return WebAssetResolution::Forbidden;
    }

    if stripped.is_empty() {
        return WebAssetResolution::SpaFallback(canon_root.join("index.html"));
    }

    let mut safe_rel = PathBuf::new();
    for comp in Path::new(stripped).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s == ".." || s.contains("..") {
                    return WebAssetResolution::Forbidden;
                }
                safe_rel.push(seg);
            }
            Component::CurDir => continue,
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return WebAssetResolution::Forbidden;
            }
        }
    }

    let candidate = canon_root.join(&safe_rel);
    if let Ok(canon_cand) = std::fs::canonicalize(&candidate) {
        if !canon_cand.starts_with(&canon_root) {
            return WebAssetResolution::Forbidden;
        }
        if canon_cand.is_file() {
            return WebAssetResolution::File(canon_cand);
        }
    }

    WebAssetResolution::SpaFallback(canon_root.join("index.html"))
}

// Static web UI serving with strict boundary checks and SPA fallback
async fn serve_web_asset(State(state): State<AppState>, uri: Uri) -> Response {
    let Some(web_dir) = &state.web_dir else {
        return (
            StatusCode::NOT_FOUND,
            "Web UI directory not configured. Build web/dist or pass --web-dir.",
        )
            .into_response();
    };

    let raw_path = uri.path();
    let req_path = if !state.runtime.base_path.is_empty() {
        raw_path
            .strip_prefix(&state.runtime.base_path)
            .filter(|rest| rest.is_empty() || rest.starts_with('/'))
            .map(|rest| if rest.is_empty() { "/" } else { rest })
            .unwrap_or(raw_path)
    } else {
        raw_path
    };
    if req_path.starts_with("/api/") {
        return (StatusCode::NOT_FOUND, Json(json!({ "error": "Not found" }))).into_response();
    }

    let target = match resolve_safe_web_asset(web_dir, req_path) {
        WebAssetResolution::File(p) | WebAssetResolution::SpaFallback(p) => p,
        WebAssetResolution::Forbidden => {
            return (StatusCode::BAD_REQUEST, "Invalid path").into_response();
        }
    };

    match fs::read(&target).await {
        Ok(bytes) => {
            let mime = mime_guess::from_path(&target).first_or_octet_stream();
            if target.file_name().and_then(|n| n.to_str()) == Some("index.html") {
                if let Ok(html) = String::from_utf8(bytes.clone()) {
                    let injected =
                        runtime::inject_base_path_into_index_html(&html, &state.runtime.base_path);
                    return (
                        [
                            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
                            (header::CACHE_CONTROL, "no-store"),
                        ],
                        injected,
                    )
                        .into_response();
                }
            }
            ([(header::CONTENT_TYPE, mime.as_ref())], bytes).into_response()
        }
        Err(_) => (
            StatusCode::NOT_FOUND,
            format!(
                "UI bundle not found at {}. Run `npm run build` in web/.",
                target.display()
            ),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::scan_library;
    use tempfile::TempDir;

    #[test]
    fn web_asset_resolver_blocks_traversal_and_absolute_paths() {
        let tmp = TempDir::new().unwrap();
        let web_dir = tmp.path().join("dist");
        std::fs::create_dir_all(web_dir.join("assets")).unwrap();
        std::fs::write(web_dir.join("index.html"), b"<html></html>").unwrap();
        std::fs::write(web_dir.join("assets/app.js"), b"console.log(1)").unwrap();

        assert_eq!(
            resolve_safe_web_asset(&web_dir, "/..//etc/passwd"),
            WebAssetResolution::Forbidden
        );
        assert_eq!(
            resolve_safe_web_asset(&web_dir, "//etc/passwd"),
            WebAssetResolution::Forbidden
        );
        assert_eq!(
            resolve_safe_web_asset(&web_dir, "/assets/../../etc/passwd"),
            WebAssetResolution::Forbidden
        );
        assert_eq!(
            resolve_safe_web_asset(&web_dir, "/assets\\app.js"),
            WebAssetResolution::Forbidden
        );

        match resolve_safe_web_asset(&web_dir, "/assets/app.js") {
            WebAssetResolution::File(p) => assert!(p.ends_with("assets/app.js")),
            other => panic!("expected File, got {other:?}"),
        }

        match resolve_safe_web_asset(&web_dir, "/dashboard") {
            WebAssetResolution::SpaFallback(p) => assert!(p.ends_with("index.html")),
            other => panic!("expected SpaFallback, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn end_to_end_remote_relay_node_enrolls_transcodes_and_stages() {
        let tmp = TempDir::new().unwrap();
        let data_dir = tmp.path().join("server-data");
        let media_dir = tmp.path().join("media");
        let cache_dir = tmp.path().join("server-cache");
        let node_data = tmp.path().join("node-data");
        let node_cache = tmp.path().join("node-cache");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&media_dir).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();

        // Generate a tiny 2s synthetic H.264 clip
        let src_file = media_dir.join("remote_sample.mp4");
        let gen = tokio::process::Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=duration=2:size=320x240:rate=24",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-b:v",
                "1800k",
            ])
            .arg(&src_file)
            .output()
            .await
            .unwrap();
        assert!(gen.status.success());

        let db = Database::connect(&data_dir.join("helm.db")).await.unwrap();
        let (events_tx, _) = broadcast::channel::<LiveEvent>(256);
        let workers = WorkerManager::new(
            db.clone(),
            events_tx.clone(),
            data_dir.clone(),
            "0.1.0-test".into(),
        )
        .await
        .unwrap();

        // Pause the embedded worker so ONLY the remote Relay node can process the file
        db.update_node(
            helm_worker::EMBEDDED_NODE_ID,
            UpdateNodeRequest {
                paused: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // Create library with CPU ultrafast HEVC profile and staging enabled
        let mut profile = TranscodeProfile::default();
        profile.hw_accel = HwAccelPreference::Cpu;
        profile.preset = "ultrafast".into();
        profile.quality = 30;
        profile.reject_if_larger = false;

        let lib = db
            .create_library(CreateLibraryRequest {
                name: "Remote Test Lib".into(),
                source_paths: vec![media_dir.to_string_lossy().to_string()],
                cache_dir: cache_dir.to_string_lossy().to_string(),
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
                health_check_mode: HealthCheckMode::Off,
                health_check_gpu: false,
                health_check_policy: None,
                transcode_profile: profile,
                flow_id: None,
                priority: 0,
                queue_order: None,
                required_node_tags: vec![],
                variables: std::collections::BTreeMap::new(),
            })
            .await
            .unwrap();

        let scan_res = scan_library(&db, &events_tx, &lib, false).await.unwrap();
        assert_eq!(scan_res.added, 1);

        let token_resp = db
            .create_enrollment_token(CreateEnrollmentTokenRequest {
                label: "Test Relay Worker".into(),
                max_uses: Some(1),
                expires_in_hours: Some(1),
            })
            .await
            .unwrap();

        let mut events = events_tx.subscribe();
        let watchers = FolderWatchManager::new(db.clone(), events_tx.clone(), Arc::new(|| {}), workers.clone());
        let state = AppState {
            db: db.clone(),
            workers: workers.clone(),
            watchers,
            events: events_tx,
            data_dir: data_dir.clone(),
            web_dir: None,
            started_at: Instant::now(),
            version: "0.1.0-test".into(),
            login_limiter: auth::LoginRateLimiter::default(),
        backups: BackupCoordinator::default(),
        oidc_states: oidc::OidcStateStore::default(),
        auth_runtime: auth::AuthRuntime::default(),
        runtime: runtime::RuntimeContext::for_tests(&data_dir),
        };

        let app = build_router(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let server_url = format!("http://{addr}");

        // Verify unauthorized relay request is rejected with 401
        let http = reqwest::Client::new();
        let unauth = http
            .get(format!("{server_url}/api/v1/relay/jobs/fake-job/source"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        // Spawn the real standalone remote node agent in HTTP Relay mode
        let agent_handle = tokio::spawn(helm_worker::agent::run_remote_node(
            helm_worker::agent::RemoteNodeConfig {
                server_url: server_url.clone(),
                token: Some(token_resp.token.clone()),
                name: Some("E2E-Relay-Node".into()),
                storage_mode: StorageMode::Relay,
                data_dir: node_data.clone(),
                cache_dir: node_cache.clone(),
                version: "0.1.0-test".into(),
                ca_cert: None,
                in_container: false,
            },
        ));

        // Apply both caps through the live control plane before starting dispatch.
        // CPU work must remain eligible even with an unreachable GPU minimum.
        let remote_id = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let LiveEvent::NodeStatusChanged { node_id, status } = events.recv().await.unwrap() {
                    if node_id != helm_worker::EMBEDDED_NODE_ID && status == "online" {
                        break node_id;
                    }
                }
            }
        }).await.expect("relay node did not enroll");
        http.patch(format!("{server_url}/api/v1/nodes/{remote_id}"))
            .json(&json!({"workerLimits": {
                "relayDownloadMbps": 2, "relayUploadMbps": 1, "minFreeVramMb": 1000000
            }}))
            .send().await.unwrap().error_for_status().unwrap();
        let started = Instant::now();
        workers.start_background_loops();

        // Poll until the remote node pulls via HTTP Relay, transcodes, uploads, and stages.
        let mut staged_file: Option<MediaFile> = None;
        for _ in 0..80 {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let page = db
                .list_files(FileQuery {
                    library_id: Some(lib.id.clone()),
                    limit: 10,
                    ..Default::default()
                })
                .await
                .unwrap();
            if let Some(f) = page.items.into_iter().next() {
                if f.status == FileStatus::Staged {
                    staged_file = Some(f);
                    break;
                }
                if f.status == FileStatus::Error {
                    panic!("Remote relay transcode failed: {:?}", f.last_error);
                }
            }
        }

        let staged = staged_file.expect("Remote relay node did not finish staging within timeout");
        assert!(staged.staged_cache_path.is_some());
        assert!(Path::new(staged.staged_cache_path.as_deref().unwrap()).exists());

        // Sequential media transfers cannot finish faster than their combined budgets.
        let input_bytes = std::fs::metadata(&src_file).unwrap().len();
        let output_bytes = std::fs::metadata(staged.staged_cache_path.as_ref().unwrap()).unwrap().len();
        let minimum_secs = input_bytes as f64 / 250_000.0 + output_bytes as f64 / 125_000.0;
        assert!(started.elapsed().as_secs_f64() >= minimum_secs - 0.01);

        // Verify persistent node credentials were saved and node is online
        assert!(node_data.join("node-credentials.json").exists());
        let nodes = db.list_nodes().await.unwrap();
        let remote = nodes
            .iter()
            .find(|n| !n.is_embedded && n.name == "E2E-Relay-Node")
            .expect("Remote node should be registered");
        assert_eq!(remote.status, "online");

        // Verify jobs table records the remote node ID
        let jobs = db.list_jobs(10, None, Some(&staged.id)).await.unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].node_id, remote.id);
        assert_eq!(jobs[0].status, JobStatus::Staged);

        // Verify live path-mapping test endpoint responds cleanly
        let map_res = workers
            .test_node_path_mappings(&remote.id, vec![])
            .await
            .unwrap();
        assert_eq!(map_res.storage_mode, StorageMode::Relay);
        assert!(!map_res.checks.is_empty());

        agent_handle.abort();
        server_handle.abort();
    }

    #[tokio::test]
    async fn remote_node_disconnect_requeues_in_flight_job() {
        let tmp = TempDir::new().unwrap();
        let data_dir = tmp.path().join("data");
        let media_dir = tmp.path().join("media");
        let cache_dir = tmp.path().join("cache");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&media_dir).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();

        let src = media_dir.join("clip.mp4");
        std::fs::write(&src, b"dummy video bytes for disconnect test").unwrap();

        let db = Database::connect(&data_dir.join("helm.db")).await.unwrap();
        let (events_tx, _) = broadcast::channel::<LiveEvent>(64);
        let workers = WorkerManager::new(
            db.clone(),
            events_tx.clone(),
            data_dir,
            "0.1.0-test".into(),
        )
        .await
        .unwrap();

        // Pause embedded worker so our simulated remote node gets the job
        db.update_node(
            helm_worker::EMBEDDED_NODE_ID,
            UpdateNodeRequest {
                paused: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let lib = db
            .create_library(CreateLibraryRequest {
                name: "Disconnect Test".into(),
                source_paths: vec![media_dir.to_string_lossy().to_string()],
                cache_dir: cache_dir.to_string_lossy().to_string(),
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
                health_check_mode: HealthCheckMode::Off,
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

        let (file, _) = db
            .upsert_scanned_file(helm_db::UpsertScannedFile {
                library_id: lib.id.clone(),
                abs_path: src.to_string_lossy().to_string(),
                relative_path: "clip.mp4".into(),
                file_name: "clip.mp4".into(),
                extension: "mp4".into(),
                size_bytes: 37,
                mtime_ms: 1000,
                initial_status: FileStatus::Queued,
                initial_health_status: HealthStatus::Unscanned,
                container: Some("mp4".into()),
                video_codec: Some("h264".into()),
                video_width: Some(1280),
                video_height: Some(720),
                video_bit_depth: Some(8),
                hdr_format: None,
                audio_codecs: vec!["aac".into()],
                subtitle_codecs: vec![],
                duration_secs: Some(10.0),
                bitrate_bps: Some(1000),
                probe_json: None,
            })
            .await
            .unwrap();

        let tok = db
            .create_enrollment_token(CreateEnrollmentTokenRequest {
                label: "DropNode".into(),
                max_uses: Some(1),
                expires_in_hours: Some(1),
            })
            .await
            .unwrap();

        let (node, _, mut rx, shutdown_rx, session_id) = workers
            .authenticate_and_register_remote_node(
                None,
                "Dropping-Worker".into(),
                tok.token,
                "linux".into(),
                "x86_64".into(),
                "0.1.0".into(),
                StorageMode::Relay,
                NodeCapabilities {
                    ffmpeg_version: Some("ffmpeg 6.1".into()),
                    ffprobe_version: Some("ffprobe 6.1".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        workers.start_background_loops();

        // Wait for AssignJob message on the remote node's channel
        let assigned = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("timed out waiting for AssignJob")
            .expect("channel closed");
        assert!(matches!(assigned, ServerToNodeMsg::AssignJob { .. }));

        let mid = db.get_file(&file.id).await.unwrap().unwrap();
        assert_eq!(mid.status, FileStatus::Processing);

        // Simulate abrupt node disconnect / heartbeat expiry -> shutdown_rx must fire so WS closes,
        // job is reaped, and file is cleanly requeued.
        workers.unregister_remote_node(&node.id, session_id).await;
        assert!(*shutdown_rx.borrow(), "shutdown_rx should signal WebSocket close");

        let after_file = db.get_file(&file.id).await.unwrap().unwrap();
        assert_eq!(after_file.status, FileStatus::Queued);
        let after_node = db.get_node(&node.id).await.unwrap().unwrap();
        assert_eq!(after_node.status, "offline");
        let jobs = db.list_jobs(10, None, Some(&file.id)).await.unwrap();
        assert_eq!(jobs[0].status, JobStatus::Failed);
    }

    #[tokio::test]
    async fn scheduler_skips_worker_missing_required_tool_and_dispatches_to_capable_node() {
        let tmp = TempDir::new().unwrap();
        let data_dir = tmp.path().join("data");
        let media_dir = tmp.path().join("media");
        let cache_dir = tmp.path().join("cache");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&media_dir).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();

        let src = media_dir.join("hb_clip.mp4");
        std::fs::write(&src, b"dummy handbrake clip").unwrap();

        let db = Database::connect(&data_dir.join("helm.db")).await.unwrap();
        let (events_tx, _) = broadcast::channel::<LiveEvent>(64);
        let workers = WorkerManager::new(
            db.clone(),
            events_tx.clone(),
            data_dir,
            "0.1.0-test".into(),
        )
        .await
        .unwrap();

        db.update_node(
            helm_worker::EMBEDDED_NODE_ID,
            UpdateNodeRequest {
                paused: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let mut hb_profile = TranscodeProfile::default();
        hb_profile.engine = MediaEngine::Handbrake;

        let lib = db
            .create_library(CreateLibraryRequest {
                name: "HandBrake Lib".into(),
                source_paths: vec![media_dir.to_string_lossy().to_string()],
                cache_dir: cache_dir.to_string_lossy().to_string(),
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
                health_check_mode: HealthCheckMode::Off,
                health_check_gpu: false,
                health_check_policy: None,
                transcode_profile: hb_profile,
                flow_id: None,
                priority: 0,
                queue_order: None,
                required_node_tags: vec![],
                variables: std::collections::BTreeMap::new(),
            })
            .await
            .unwrap();

        db.upsert_scanned_file(helm_db::UpsertScannedFile {
            library_id: lib.id.clone(),
            abs_path: src.to_string_lossy().to_string(),
            relative_path: "hb_clip.mp4".into(),
            file_name: "hb_clip.mp4".into(),
            extension: "mp4".into(),
            size_bytes: 20,
            mtime_ms: 1000,
            initial_status: FileStatus::Queued,
            initial_health_status: HealthStatus::Unscanned,
            container: Some("mp4".into()),
            video_codec: Some("h264".into()),
            video_width: Some(1280),
            video_height: Some(720),
            video_bit_depth: Some(8),
            hdr_format: None,
            audio_codecs: vec!["aac".into()],
            subtitle_codecs: vec![],
            duration_secs: Some(10.0),
            bitrate_bps: Some(1000),
            probe_json: None,
        })
        .await
        .unwrap();

        let tok = db
            .create_enrollment_token(CreateEnrollmentTokenRequest {
                label: "ToolsTest".into(),
                max_uses: Some(3),
                expires_in_hours: Some(1),
            })
            .await
            .unwrap();

        // High-priority node WITHOUT HandBrakeCLI
        let (no_hb_node, _, mut no_hb_rx, _, _) = workers
            .authenticate_and_register_remote_node(
                None,
                "No-HandBrake".into(),
                tok.token.clone(),
                "linux".into(),
                "x86_64".into(),
                "0.1.0".into(),
                StorageMode::Relay,
                NodeCapabilities {
                    ffmpeg_version: Some("ffmpeg 6.1".into()),
                    ffprobe_version: Some("ffprobe 6.1".into()),
                    handbrake_version: None,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        db.update_node(
            &no_hb_node.id,
            UpdateNodeRequest {
                priority: Some(50),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // A capable GPU worker with too little free VRAM must leave the job queued.
        let gpu_caps = NodeCapabilities {
            ffmpeg_version: Some("ffmpeg 6.1".into()),
            ffprobe_version: Some("ffprobe 6.1".into()),
            handbrake_version: Some("HandBrake 1.7.2".into()),
            hw_encoders: vec!["hevc_nvenc".into()],
            ..Default::default()
        };
        let (low, _, mut low_rx, _, low_session) = workers
            .authenticate_and_register_remote_node(
                None, "Low VRAM".into(), tok.token.clone(), "linux".into(),
                "x86_64".into(), "test".into(), StorageMode::Relay, gpu_caps.clone(),
            ).await.unwrap();
        let threshold = WorkerLimitsPatch {
            min_free_vram_mb: Some(1024),
            ..Default::default()
        };
        db.update_node(&low.id, UpdateNodeRequest {
            priority: Some(40),
            worker_limits: Some(threshold.clone()),
            ..Default::default()
        }).await.unwrap();
        let mut metrics = NodeMetrics {
            gpu_vram_used_mb: Some(3073),
            gpu_vram_total_mb: Some(4096),
            ..Default::default()
        };
        workers.handle_remote_heartbeat(&low.id, low_session, metrics.clone(), vec![]).await;

        // Lower-priority node WITH HandBrakeCLI
        let (hb_node, _, mut hb_rx, _, hb_session) = workers
            .authenticate_and_register_remote_node(
                None,
                "Has-HandBrake".into(),
                tok.token,
                "linux".into(),
                "x86_64".into(),
                "0.1.0".into(),
                StorageMode::Relay,
                gpu_caps,
            )
            .await
            .unwrap();
        db.update_node(
            &hb_node.id,
            UpdateNodeRequest {
                priority: Some(10),
                worker_limits: Some(threshold),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        metrics.gpu_vram_used_mb = Some(3072);
        workers.handle_remote_heartbeat(&hb_node.id, hb_session, metrics, vec![]).await;
        workers.start_background_loops();

        let assigned = tokio::time::timeout(Duration::from_secs(5), hb_rx.recv())
            .await
            .expect("capable HandBrake node should receive job")
            .expect("channel closed");
        assert!(matches!(assigned, ServerToNodeMsg::AssignJob { .. }));
        assert!(low_rx.try_recv().is_err(), "low VRAM must block GPU dispatch");
        assert!(
            no_hb_rx.try_recv().is_err(),
            "worker missing HandBrakeCLI must not claim a HandBrake job"
        );
    }

    #[tokio::test]
    async fn remote_flow_mp4_output_verifies_despite_mkv_profile_and_rejects_late_relay_upload() {
        let tmp = TempDir::new().unwrap();
        let data_dir = tmp.path().join("data");
        let media_dir = tmp.path().join("media");
        let cache_dir = tmp.path().join("cache");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&media_dir).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();

        // Create a real synthetic MP4 clip as both source and simulated encoded MP4 output
        let src_mp4 = media_dir.join("input.mkv");
        let encoded_mp4 = tmp.path().join("encoded.mp4");
        let gen = tokio::process::Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=duration=2:size=320x240:rate=24",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
            ])
            .arg(&encoded_mp4)
            .output()
            .await
            .unwrap();
        assert!(gen.status.success());
        std::fs::copy(&encoded_mp4, &src_mp4).unwrap();

        let db = Database::connect(&data_dir.join("helm.db")).await.unwrap();
        let (events_tx, _) = broadcast::channel::<LiveEvent>(64);
        let workers = WorkerManager::new(
            db.clone(),
            events_tx.clone(),
            data_dir,
            "0.1.0-test".into(),
        )
        .await
        .unwrap();

        db.update_node(
            helm_worker::EMBEDDED_NODE_ID,
            UpdateNodeRequest {
                paused: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // Flow outputs MP4 while the library's unused quick profile specifies MKV!
        let mp4_flow = db
            .create_flow(CreateFlowRequest {
                name: "MP4 Flow".into(),
                description: "Outputs mp4".into(),
                is_template: false,
                graph: FlowGraph {
                    nodes: vec![
                        FlowNode {
                            id: "n1".into(),
                            block_type: "input_file".into(),
                            label: "In".into(),
                            position: FlowPosition { x: 0.0, y: 0.0 },
                            config: serde_json::Map::new(),
                        },
                        FlowNode {
                            id: "n2".into(),
                            block_type: "ffmpeg_begin".into(),
                            label: "Begin MP4".into(),
                            position: FlowPosition { x: 100.0, y: 0.0 },
                            config: serde_json::from_value(json!({"container": "mp4", "hwAccel": "cpu"})).unwrap(),
                        },
                        FlowNode {
                            id: "n3".into(),
                            block_type: "ffmpeg_execute".into(),
                            label: "Exec".into(),
                            position: FlowPosition { x: 200.0, y: 0.0 },
                            config: serde_json::Map::new(),
                        },
                        FlowNode {
                            id: "n4".into(),
                            block_type: "stage_for_approval".into(),
                            label: "Stage".into(),
                            position: FlowPosition { x: 300.0, y: 0.0 },
                            config: serde_json::Map::new(),
                        },
                    ],
                    edges: vec![
                        FlowEdge { id: "e1".into(), source: "n1".into(), source_handle: "out".into(), target: "n2".into(), target_handle: "in".into() },
                        FlowEdge { id: "e2".into(), source: "n2".into(), source_handle: "out".into(), target: "n3".into(), target_handle: "in".into() },
                        FlowEdge { id: "e3".into(), source: "n3".into(), source_handle: "success".into(), target: "n4".into(), target_handle: "in".into() },
                    ],
                },
            })
            .await
            .unwrap();

        let mut quick_mkv = TranscodeProfile::default();
        quick_mkv.target_container = "mkv".into();

        let lib = db
            .create_library(CreateLibraryRequest {
                name: "Flow MP4 Lib".into(),
                source_paths: vec![media_dir.to_string_lossy().to_string()],
                cache_dir: cache_dir.to_string_lossy().to_string(),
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
                health_check_mode: HealthCheckMode::Off,
                health_check_gpu: false,
                health_check_policy: None,
                transcode_profile: quick_mkv,
                flow_id: Some(mp4_flow.id.clone()),
                priority: 0,
                queue_order: None,
                required_node_tags: vec![],
                variables: std::collections::BTreeMap::new(),
            })
            .await
            .unwrap();

        let scan = scan_library(&db, &events_tx, &lib, false).await.unwrap();
        assert_eq!(scan.added, 1);

        let tok = db
            .create_enrollment_token(CreateEnrollmentTokenRequest {
                label: "FlowNode".into(),
                max_uses: Some(1),
                expires_in_hours: Some(1),
            })
            .await
            .unwrap();

        let (node, _, mut rx, _, _) = workers
            .authenticate_and_register_remote_node(
                None,
                "Flow-Worker".into(),
                tok.token,
                "linux".into(),
                "x86_64".into(),
                "0.1.0".into(),
                StorageMode::Relay,
                NodeCapabilities {
                    ffmpeg_version: Some("ffmpeg 6.1".into()),
                    ffprobe_version: Some("ffprobe 6.1".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        workers.start_background_loops();

        let assigned = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("timed out waiting for AssignJob")
            .expect("channel closed");
        let ServerToNodeMsg::AssignJob { assignment } = assigned else {
            panic!("expected AssignJob");
        };
        let relay_tok = assignment.relay_token.clone().unwrap();

        // 1. Reserve TWO distinct uploads before finalizing (simulating concurrent/rogue second PUT)
        let (up1_id, up1_part, up1_final) = workers
            .begin_relay_upload(&assignment.job_id, &relay_tok, Some("mp4"))
            .await
            .unwrap();
        let (up2_id, up2_part, up2_final) = workers
            .begin_relay_upload(&assignment.job_id, &relay_tok, Some("mp4"))
            .await
            .unwrap();
        assert_ne!(up1_part, up2_part);
        assert_ne!(up1_final, up2_final);

        // Complete upload #1 with valid MP4 bytes
        std::fs::copy(&encoded_mp4, &up1_part).unwrap();
        workers
            .complete_relay_upload(&assignment.job_id, &relay_tok, &up1_id, &up1_part, up1_final.clone())
            .await
            .unwrap();

        // Write malicious/corrupt bytes into upload #2's part file, but finish job BEFORE upload #2 commits
        std::fs::write(&up2_part, b"corrupt attacker bytes").unwrap();

        let mp4_size = std::fs::metadata(&encoded_mp4).unwrap().len() as i64;
        workers
            .handle_remote_job_finished(
                &node.id,
                assignment.job_id.clone(),
                RemoteJobResult::TranscodeOutput {
                    target_container: "mp4".into(),
                    size_bytes: mp4_size,
                    cache_file_name: None,
                    uploaded_to_relay: true,
                    want_stage: true,
                    last_command: Some("ffmpeg ...".into()),
                    post_webhooks: vec![],
                    quality_metrics: None,
                },
            )
            .await;

        // Upload #2 attempting to complete after finalization must be rejected and cleaned up,
        // and upload #1's verified MP4 output must remain intact and Staged!
        let late_res = workers
            .complete_relay_upload(&assignment.job_id, &relay_tok, &up2_id, &up2_part, up2_final.clone())
            .await;
        assert!(late_res.is_err());
        assert!(!up2_final.exists());

        let after = db.get_file(&assignment.file.id).await.unwrap().unwrap();
        assert_eq!(after.status, FileStatus::Staged);
        assert_eq!(
            after.staged_cache_path.as_deref(),
            Some(up1_final.to_string_lossy().as_ref())
        );
        assert!(up1_final.exists());
    }

    #[tokio::test]
    async fn remote_worker_cannot_bypass_flow_staging_policy_and_unused_upload_is_cleaned() {
        let tmp = TempDir::new().unwrap();
        let data_dir = tmp.path().join("data");
        let media_dir = tmp.path().join("media");
        let cache_dir = tmp.path().join("cache");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&media_dir).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();

        let src_mkv = media_dir.join("input.mkv");
        let encoded_mp4 = tmp.path().join("encoded.mp4");
        let gen = tokio::process::Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=duration=2:size=320x240:rate=24",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
            ])
            .arg(&encoded_mp4)
            .output()
            .await
            .unwrap();
        assert!(gen.status.success());
        std::fs::copy(&encoded_mp4, &src_mkv).unwrap();

        let db = Database::connect(&data_dir.join("helm.db")).await.unwrap();
        let (events_tx, _) = broadcast::channel::<LiveEvent>(64);
        let workers = WorkerManager::new(
            db.clone(),
            events_tx.clone(),
            data_dir,
            "0.1.0-test".into(),
        )
        .await
        .unwrap();

        db.update_node(
            helm_worker::EMBEDDED_NODE_ID,
            UpdateNodeRequest {
                paused: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // Flow ONLY permits staging (`stage_for_approval`), NOT `replace_original`
        let stage_only_flow = db
            .create_flow(CreateFlowRequest {
                name: "Stage Only MP4".into(),
                description: "Staging required".into(),
                is_template: false,
                graph: FlowGraph {
                    nodes: vec![
                        FlowNode {
                            id: "n1".into(),
                            block_type: "input_file".into(),
                            label: "In".into(),
                            position: FlowPosition { x: 0.0, y: 0.0 },
                            config: serde_json::Map::new(),
                        },
                        FlowNode {
                            id: "n2".into(),
                            block_type: "ffmpeg_begin".into(),
                            label: "MP4".into(),
                            position: FlowPosition { x: 100.0, y: 0.0 },
                            config: serde_json::from_value(json!({"container": "mp4", "hwAccel": "cpu"})).unwrap(),
                        },
                        FlowNode {
                            id: "n3".into(),
                            block_type: "ffmpeg_execute".into(),
                            label: "Exec".into(),
                            position: FlowPosition { x: 200.0, y: 0.0 },
                            config: serde_json::Map::new(),
                        },
                        FlowNode {
                            id: "n4".into(),
                            block_type: "stage_for_approval".into(),
                            label: "Stage".into(),
                            position: FlowPosition { x: 300.0, y: 0.0 },
                            config: serde_json::Map::new(),
                        },
                    ],
                    edges: vec![
                        FlowEdge { id: "e1".into(), source: "n1".into(), source_handle: "out".into(), target: "n2".into(), target_handle: "in".into() },
                        FlowEdge { id: "e2".into(), source: "n2".into(), source_handle: "out".into(), target: "n3".into(), target_handle: "in".into() },
                        FlowEdge { id: "e3".into(), source: "n3".into(), source_handle: "success".into(), target: "n4".into(), target_handle: "in".into() },
                    ],
                },
            })
            .await
            .unwrap();

        let lib = db
            .create_library(CreateLibraryRequest {
                name: "Stage Guard Lib".into(),
                source_paths: vec![media_dir.to_string_lossy().to_string()],
                cache_dir: cache_dir.to_string_lossy().to_string(),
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
                health_check_mode: HealthCheckMode::Off,
                health_check_gpu: false,
                health_check_policy: None,
                transcode_profile: TranscodeProfile::default(),
                flow_id: Some(stage_only_flow.id.clone()),
                priority: 0,
                queue_order: None,
                required_node_tags: vec![],
                variables: std::collections::BTreeMap::new(),
            })
            .await
            .unwrap();

        scan_library(&db, &events_tx, &lib, false).await.unwrap();

        let tok = db
            .create_enrollment_token(CreateEnrollmentTokenRequest {
                label: "RogueNode".into(),
                max_uses: Some(1),
                expires_in_hours: Some(1),
            })
            .await
            .unwrap();

        let (node, _, mut rx, _, _) = workers
            .authenticate_and_register_remote_node(
                None,
                "Rogue-Worker".into(),
                tok.token,
                "linux".into(),
                "x86_64".into(),
                "0.1.0".into(),
                StorageMode::Relay,
                NodeCapabilities {
                    ffmpeg_version: Some("ffmpeg 6.1".into()),
                    ffprobe_version: Some("ffprobe 6.1".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        workers.start_background_loops();

        let ServerToNodeMsg::AssignJob { assignment } =
            tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .unwrap()
                .unwrap()
        else {
            panic!("expected AssignJob");
        };
        let relay_tok = assignment.relay_token.clone().unwrap();

        let (up_id, up_part, up_final) = workers
            .begin_relay_upload(&assignment.job_id, &relay_tok, Some("mp4"))
            .await
            .unwrap();
        std::fs::copy(&encoded_mp4, &up_part).unwrap();
        workers
            .complete_relay_upload(&assignment.job_id, &relay_tok, &up_id, &up_part, up_final.clone())
            .await
            .unwrap();

        // Worker attempts to bypass staging by sending want_stage = false
        workers
            .handle_remote_job_finished(
                &node.id,
                assignment.job_id.clone(),
                RemoteJobResult::TranscodeOutput {
                    target_container: "mp4".into(),
                    size_bytes: std::fs::metadata(&encoded_mp4).unwrap().len() as i64,
                    cache_file_name: None,
                    uploaded_to_relay: true,
                    want_stage: false,
                    last_command: None,
                    post_webhooks: vec![],
                    quality_metrics: None,
                },
            )
            .await;

        // Server must reject bypass, leave original intact, mark Error, and clean up relay upload!
        assert!(src_mkv.exists(), "original source must remain untouched");
        assert!(!up_final.exists(), "unused relay upload must be cleaned up");
        let after = db.get_file(&assignment.file.id).await.unwrap().unwrap();
        assert_eq!(after.status, FileStatus::Error);
        assert!(after
            .last_error
            .as_deref()
            .unwrap_or("")
            .contains("only permits staging"));
    }

    #[tokio::test]
    async fn phase4_auth_scoped_keys_plugins_and_live_backup_restore_end_to_end() {
        let dir = TempDir::new().unwrap();
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let db = Database::connect(&data_dir.join("helm.db")).await.unwrap();
        let (events_tx, _) = broadcast::channel::<LiveEvent>(64);
        let workers = WorkerManager::new(
            db.clone(),
            events_tx.clone(),
            data_dir.clone(),
            "0.1.0-test".into(),
        )
        .await
        .unwrap();
        let watchers = FolderWatchManager::new(db.clone(), events_tx.clone(), Arc::new(|| {}), workers.clone());
        let state = AppState {
            db: db.clone(),
            workers: workers.clone(),
            watchers,
            events: events_tx,
            data_dir: data_dir.clone(),
            web_dir: None,
            started_at: Instant::now(),
            version: "0.1.0-test".into(),
            login_limiter: auth::LoginRateLimiter::default(),
        backups: BackupCoordinator::default(),
        oidc_states: oidc::OidcStateStore::default(),
        auth_runtime: auth::AuthRuntime::default(),
        runtime: runtime::RuntimeContext::for_tests(&data_dir),
        };

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, build_router(state)).await;
        });

        let base = format!("http://{addr}");
        let client = reqwest::Client::new();

        // 1. Auth disabled initially -> API is open
        let r = client.get(format!("{base}/api/v1/libraries")).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);

        // 2. Setup initial admin -> sets HttpOnly session cookie & enables auth
        let setup_res = client
            .post(format!("{base}/api/v1/auth/setup"))
            .json(&json!({ "username": "admin", "password": "strongpassword123" }))
            .send()
            .await
            .unwrap();
        assert_eq!(setup_res.status(), StatusCode::OK);
        let set_cookie = setup_res
            .headers()
            .get(header::SET_COOKIE)
            .expect("setup must set session cookie")
            .to_str()
            .unwrap()
            .to_string();
        assert!(set_cookie.contains("helm_session="));
        assert!(set_cookie.contains("HttpOnly"));
        let cookie_pair = set_cookie.split(';').next().unwrap().to_string();

        // Second setup attempt must be rejected with 409
        let dup_setup = client
            .post(format!("{base}/api/v1/auth/setup"))
            .json(&json!({ "username": "evil", "password": "strongpassword123" }))
            .send()
            .await
            .unwrap();
        assert_eq!(dup_setup.status(), StatusCode::CONFLICT);

        // 3. Unauthenticated request now returns 401; /health hides dataDir
        let unauth = client.get(format!("{base}/api/v1/libraries")).send().await.unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
        let health_unauth: serde_json::Value = client
            .get(format!("{base}/health"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(health_unauth.get("dataDir").is_none());

        // 4. Cross-origin cookie mutation is rejected (CSRF protection)
        let csrf_res = client
            .post(format!("{base}/api/v1/system/backup"))
            .header(header::COOKIE, &cookie_pair)
            .header(header::ORIGIN, "https://evil.example")
            .send()
            .await
            .unwrap();
        assert_eq!(csrf_res.status(), StatusCode::FORBIDDEN);

        // 5. Create read-scoped AND write-scoped API keys and verify scope enforcement
        let key_res: CreateApiKeyResponse = client
            .post(format!("{base}/api/v1/auth/api-keys"))
            .header(header::COOKIE, &cookie_pair)
            .json(&json!({ "name": "CI Reader", "scope": "read" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let write_key_res: CreateApiKeyResponse = client
            .post(format!("{base}/api/v1/auth/api-keys"))
            .header(header::COOKIE, &cookie_pair)
            .json(&json!({ "name": "Operator Key", "scope": "write" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        let read_ok = client
            .get(format!("{base}/api/v1/libraries"))
            .header("X-Api-Key", &key_res.api_key)
            .send()
            .await
            .unwrap();
        assert_eq!(read_ok.status(), StatusCode::OK);
        let read_write_denied = client
            .post(format!("{base}/api/v1/system/backup"))
            .header("X-Api-Key", &key_res.api_key)
            .send()
            .await
            .unwrap();
        assert_eq!(read_write_denied.status(), StatusCode::FORBIDDEN);
        let read_users_denied = client
            .get(format!("{base}/api/v1/auth/users"))
            .header("X-Api-Key", &key_res.api_key)
            .send()
            .await
            .unwrap();
        assert_eq!(read_users_denied.status(), StatusCode::FORBIDDEN);

        // Operators cannot adjust storage totals, manage backups or retarget integrations.
        let adjustment_denied = client
            .post(format!("{base}/api/v1/stats/space-saved"))
            .header("X-Api-Key", &write_key_res.api_key)
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(adjustment_denied.status(), StatusCode::FORBIDDEN);
        let write_backup_denied = client
            .post(format!("{base}/api/v1/system/backup"))
            .header("X-Api-Key", &write_key_res.api_key)
            .send()
            .await
            .unwrap();
        assert_eq!(write_backup_denied.status(), StatusCode::FORBIDDEN);
        let write_backups_list_denied = client
            .get(format!("{base}/api/v1/system/backups"))
            .header("X-Api-Key", &write_key_res.api_key)
            .send()
            .await
            .unwrap();
        assert_eq!(write_backups_list_denied.status(), StatusCode::FORBIDDEN);

        // Create Discord integration as admin, verify non-admin GET redacts webhook token AND
        // write scope cannot retarget it
        let discord: IntegrationRecord = client
            .post(format!("{base}/api/v1/integrations"))
            .header(header::COOKIE, &cookie_pair)
            .json(&json!({
                "name": "Discord Ops",
                "kind": "discord",
                "url": "https://discord.com/api/webhooks/123456/super-secret-webhook-token",
                "events": ["on_job_completed"]
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let read_integs: Vec<IntegrationRecord> = client
            .get(format!("{base}/api/v1/integrations"))
            .header("X-Api-Key", &key_res.api_key)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(read_integs.len(), 1);
        assert!(
            !read_integs[0].url.contains("super-secret-webhook-token"),
            "non-admin listing must redact Discord webhook bearer token"
        );
        let write_patch_integ_denied = client
            .patch(format!("{base}/api/v1/integrations/{}", discord.id))
            .header("X-Api-Key", &write_key_res.api_key)
            .json(&json!({ "url": "https://attacker.example/steal" }))
            .send()
            .await
            .unwrap();
        assert_eq!(write_patch_integ_denied.status(), StatusCode::FORBIDDEN);

        // 6. Create and test an external Bash plugin
        let plugin: PluginRecord = client
            .post(format!("{base}/api/v1/plugins"))
            .header(header::COOKIE, &cookie_pair)
            .json(&json!({
                "slug": "hello-plugin",
                "name": "Hello Plugin",
                "runtime": "bash",
                "scriptContent": "#!/usr/bin/env bash\necho '{\"branch\":\"pass\",\"message\":\"hi from plugin\"}'\n",
                "timeoutSecs": 15,
                "enabled": true
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let test_res: PluginTestResult = client
            .post(format!("{base}/api/v1/plugins/{}/test", plugin.id))
            .header(header::COOKIE, &cookie_pair)
            .json(&json!({ "config": {} }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(test_res.ok);
        assert_eq!(test_res.branch, "pass");
        assert_eq!(test_res.message, "hi from plugin");

        // 7. Create backup, delete plugin, restore backup -> plugin comes back live AND auth stays intact!
        let token = db.create_enrollment_token(CreateEnrollmentTokenRequest {
            label: "Restore limits".into(), max_uses: Some(1), expires_in_hours: None,
        }).await.unwrap();
        let (remote, _, mut rx, _, session_id) = workers.authenticate_and_register_remote_node(
            None, "Restore test".into(), token.token, "linux".into(), "x86_64".into(),
            "test".into(), StorageMode::Relay, NodeCapabilities::default(),
        ).await.unwrap();
        // Heartbeats must remain independent of slow operations holding the scheduler lock.
        let lock = workers.lock_state().await;
        tokio::time::timeout(Duration::from_secs(2), workers.handle_remote_heartbeat(
            &remote.id, session_id, NodeMetrics::default(), vec![],
        )).await.expect("heartbeat blocked on scheduler");
        drop(lock);
        let bk: serde_json::Value = client
            .post(format!("{base}/api/v1/system/backup"))
            .header(header::COOKIE, &cookie_pair)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let bk_name = bk["name"].as_str().unwrap().to_string();

        client.patch(format!("{base}/api/v1/nodes/{}", remote.id))
            .header(header::COOKIE, &cookie_pair)
            .json(&json!({"workerLimits": {"relayUploadMbps": 8}}))
            .send().await.unwrap().error_for_status().unwrap();
        assert!(matches!(rx.try_recv(), Ok(ServerToNodeMsg::ConfigUpdate {
            worker_limits, ..
        }) if worker_limits.relay_upload_mbps == 8));

        let del = client
            .delete(format!("{base}/api/v1/plugins/{}", plugin.id))
            .header(header::COOKIE, &cookie_pair)
            .send()
            .await
            .unwrap();
        assert_eq!(del.status(), StatusCode::OK);
        assert!(db.get_plugin(&plugin.id).await.unwrap().is_none());

        let restore = client
            .post(format!("{base}/api/v1/system/backups/{bk_name}/restore"))
            .header(header::COOKIE, &cookie_pair)
            .send()
            .await
            .unwrap();
        assert_eq!(restore.status(), StatusCode::OK);
        assert!(matches!(rx.try_recv(), Ok(ServerToNodeMsg::ConfigUpdate {
            worker_limits, ..
        }) if worker_limits.relay_upload_mbps == 0));
        assert!(db.get_plugin(&plugin.id).await.unwrap().is_some());
        assert!(db.is_auth_enabled().await.unwrap());

        server_task.abort();
    }

    #[tokio::test]
    async fn sub_flow_api_blocks_cycles_missing_refs_and_in_use_deletes() {
        let dir = TempDir::new().unwrap();
        let db = Database::connect(&dir.path().join("helm.db")).await.unwrap();
        let (events, _) = broadcast::channel(64);
        let workers = WorkerManager::new(db.clone(), events.clone(), dir.path().to_path_buf(), "test".into())
            .await
            .unwrap();
        let watchers = FolderWatchManager::new(db.clone(), events.clone(), Arc::new(|| {}), workers.clone());
        let state = AppState {
            db: db.clone(),
            workers,
            watchers,
            events,
            data_dir: dir.path().to_path_buf(),
            web_dir: None,
            started_at: Instant::now(),
            version: "test".into(),
            login_limiter: auth::LoginRateLimiter::default(),
        backups: BackupCoordinator::default(),
        oidc_states: oidc::OidcStateStore::default(),
        auth_runtime: auth::AuthRuntime::default(),
        runtime: runtime::RuntimeContext::for_tests(dir.path()),
        };
        let app = build_router(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = reqwest::Client::new();

        // 1. Create leaf flow A
        let flow_a: FlowRecord = client
            .post(format!("{base}/api/v1/flows"))
            .json(&json!({
                "name": "Stage A",
                "description": "",
                "graph": {
                    "nodes": [{"id": "n1", "blockType": "input_file", "label": "In", "position": {"x": 0, "y": 0}, "config": {}}],
                    "edges": []
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        // 2. Reject creating flow referencing missing sub-flow ID
        let bad_create = client
            .post(format!("{base}/api/v1/flows"))
            .json(&json!({
                "name": "Bad Parent",
                "description": "",
                "graph": {
                    "nodes": [
                        {"id": "n1", "blockType": "input_file", "label": "In", "position": {"x": 0, "y": 0}, "config": {}},
                        {"id": "n2", "blockType": "sub_flow", "label": "Call", "position": {"x": 200, "y": 0}, "config": {"flowId": "does-not-exist", "inputSource": "working"}}
                    ],
                    "edges": [{"id": "e1", "source": "n1", "sourceHandle": "out", "target": "n2", "targetHandle": "in"}]
                }
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_create.status(), StatusCode::BAD_REQUEST);

        // 3. Create parent flow B referencing Stage A
        let flow_b: FlowRecord = client
            .post(format!("{base}/api/v1/flows"))
            .json(&json!({
                "name": "Parent B",
                "description": "",
                "graph": {
                    "nodes": [
                        {"id": "n1", "blockType": "input_file", "label": "In", "position": {"x": 0, "y": 0}, "config": {}},
                        {"id": "n2", "blockType": "sub_flow", "label": "Call A", "position": {"x": 200, "y": 0}, "config": {"flowId": flow_a.id, "inputSource": "working"}}
                    ],
                    "edges": [{"id": "e1", "source": "n1", "sourceHandle": "out", "target": "n2", "targetHandle": "in"}]
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        // 4. Reject updating Stage A to call Parent B (2-node cycle)
        let cyc_upd = client
            .patch(format!("{base}/api/v1/flows/{}", flow_a.id))
            .json(&json!({
                "graph": {
                    "nodes": [
                        {"id": "n1", "blockType": "input_file", "label": "In", "position": {"x": 0, "y": 0}, "config": {}},
                        {"id": "n2", "blockType": "sub_flow", "label": "Call B", "position": {"x": 200, "y": 0}, "config": {"flowId": flow_b.id, "inputSource": "working"}}
                    ],
                    "edges": [{"id": "e1", "source": "n1", "sourceHandle": "out", "target": "n2", "targetHandle": "in"}]
                }
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(cyc_upd.status(), StatusCode::BAD_REQUEST);

        // 5. Reject deleting Stage A while Parent B references it (409 Conflict)
        let del_conflict = client
            .delete(format!("{base}/api/v1/flows/{}", flow_a.id))
            .send()
            .await
            .unwrap();
        assert_eq!(del_conflict.status(), StatusCode::CONFLICT);

        // 6. Delete Parent B, then deleting Stage A succeeds
        let del_b = client
            .delete(format!("{base}/api/v1/flows/{}", flow_b.id))
            .send()
            .await
            .unwrap();
        assert_eq!(del_b.status(), StatusCode::OK);
        let del_a = client
            .delete(format!("{base}/api/v1/flows/{}", flow_a.id))
            .send()
            .await
            .unwrap();
        assert_eq!(del_a.status(), StatusCode::OK);

        server_task.abort();
    }

    #[tokio::test]
    async fn queue_ordering_and_filtering_api_end_to_end() {
        let dir = TempDir::new().unwrap();
        let media_dir = dir.path().join("media");
        let cache_dir = dir.path().join("cache");
        std::fs::create_dir_all(&media_dir).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();

        let db = Database::connect(&dir.path().join("helm.db")).await.unwrap();
        let (events, _) = broadcast::channel(64);
        let workers = WorkerManager::new(db.clone(), events.clone(), dir.path().to_path_buf(), "test".into())
            .await
            .unwrap();
        let watchers = FolderWatchManager::new(db.clone(), events.clone(), Arc::new(|| {}), workers.clone());
        let state = AppState {
            db: db.clone(),
            workers,
            watchers,
            events,
            data_dir: dir.path().to_path_buf(),
            web_dir: None,
            started_at: Instant::now(),
            version: "test".into(),
            login_limiter: auth::LoginRateLimiter::default(),
        backups: BackupCoordinator::default(),
        oidc_states: oidc::OidcStateStore::default(),
        auth_runtime: auth::AuthRuntime::default(),
        runtime: runtime::RuntimeContext::for_tests(dir.path()),
        };
        let app = build_router(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = reqwest::Client::new();

        // 1. Reject out-of-range library priority
        let bad_prio = client
            .post(format!("{base}/api/v1/libraries"))
            .json(&json!({
                "name": "Bad Prio",
                "sourcePaths": [media_dir.to_string_lossy()],
                "cacheDir": cache_dir.to_string_lossy(),
                "priority": 5000
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_prio.status(), StatusCode::BAD_REQUEST);

        // 2. Create library with priority + queueOrder, then reset queueOrder to null (inherit)
        let lib: Library = client
            .post(format!("{base}/api/v1/libraries"))
            .json(&json!({
                "name": "Priority Lib",
                "sourcePaths": [media_dir.to_string_lossy()],
                "cacheDir": cache_dir.to_string_lossy(),
                "priority": 25,
                "queueOrder": "largest_first"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(lib.priority, 25);
        assert_eq!(lib.queue_order, Some(QueueOrder::LargestFirst));

        let updated: Library = client
            .patch(format!("{base}/api/v1/libraries/{}", lib.id))
            .json(&json!({ "queueOrder": null }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(updated.priority, 25);
        assert_eq!(updated.queue_order, None);

        for invalid in [json!({"queue_priority":"fast"}), json!({"alternate_libraries":"false"}), json!({"use_file_priority":0})] {
            let response = client.put(format!("{base}/api/v1/system/settings"))
                .json(&invalid).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }

        // 3. System settings validates queue_order enum strictly
        let bad_set = client
            .put(format!("{base}/api/v1/system/settings"))
            .json(&json!({ "queue_order": "random_nonsense" }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_set.status(), StatusCode::BAD_REQUEST);

        let ok_set = client
            .put(format!("{base}/api/v1/system/settings"))
            .json(&json!({ "queue_order": "  BITRATE_DESC  " }))
            .send()
            .await
            .unwrap();
        assert_eq!(ok_set.status(), StatusCode::OK);
        let saved_settings: serde_json::Map<String, serde_json::Value> =
            ok_set.json().await.unwrap();
        assert_eq!(
            saved_settings.get("queue_order").and_then(|v| v.as_str()),
            Some("bitrate_desc")
        );
        assert_eq!(db.get_global_queue_order().await.unwrap(), QueueOrder::BitrateDesc);

        // 4. Files query rejects invalid sortBy / hdr / negative minSizeMb
        let bad_sort = client
            .get(format!("{base}/api/v1/files?sortBy=drop_table"))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_sort.status(), StatusCode::BAD_REQUEST);

        let bad_hdr = client
            .get(format!("{base}/api/v1/files?hdr=bogus"))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_hdr.status(), StatusCode::BAD_REQUEST);

        let bad_size = client
            .get(format!("{base}/api/v1/files?minSizeMb=-10"))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_size.status(), StatusCode::BAD_REQUEST);

        let neg_height = client
            .get(format!("{base}/api/v1/files?minHeight=-1080"))
            .send()
            .await
            .unwrap();
        assert_eq!(neg_height.status(), StatusCode::BAD_REQUEST);

        let inverted_height = client
            .get(format!("{base}/api/v1/files?minHeight=2160&maxHeight=1080"))
            .send()
            .await
            .unwrap();
        assert_eq!(inverted_height.status(), StatusCode::BAD_REQUEST);

        let inverted_size = client
            .get(format!("{base}/api/v1/files?minSizeMb=500&maxSizeMb=100"))
            .send()
            .await
            .unwrap();
        assert_eq!(inverted_size.status(), StatusCode::BAD_REQUEST);

        // Insert a 10 MB file and verify maxSizeMb=0 and maxSizeMb=0.0000001 strictly exclude it
        db.upsert_scanned_file(helm_db::UpsertScannedFile {
            library_id: lib.id.clone(),
            abs_path: media_dir.join("sample.mkv").to_string_lossy().to_string(),
            relative_path: "sample.mkv".into(),
            file_name: "sample.mkv".into(),
            extension: "mkv".into(),
            size_bytes: 10 * 1024 * 1024,
            mtime_ms: 1000,
            initial_status: FileStatus::Queued,
            initial_health_status: HealthStatus::Queued,
            container: Some("mkv".into()),
            video_codec: Some("hevc".into()),
            video_width: Some(1920),
            video_height: Some(1080),
            video_bit_depth: Some(10),
            hdr_format: Some("HDR10".into()),
            audio_codecs: vec!["aac".into()],
            subtitle_codecs: vec![],
            duration_secs: Some(60.0),
            bitrate_bps: Some(5_000_000),
            probe_json: None,
        })
        .await
        .unwrap();

        let tiny_max: PagedResult<MediaFile> = client
            .get(format!("{base}/api/v1/files?maxSizeMb=0.0000001"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(tiny_max.total, 0);

        let zero_max: PagedResult<MediaFile> = client
            .get(format!("{base}/api/v1/files?maxSizeMb=0"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(zero_max.total, 0);

        let ok_files = client
            .get(format!("{base}/api/v1/files?sortBy=queue_order&videoCodec=hevc&hdr=any_hdr&minHeight=1080&minSizeMb=1"))
            .send()
            .await
            .unwrap();
        assert_eq!(ok_files.status(), StatusCode::OK);
        let ok_body: PagedResult<MediaFile> = ok_files.json().await.unwrap();
        assert_eq!(ok_body.total, 1);

        server_task.abort();
    }

    #[tokio::test]
    async fn plugin_registry_flow_bundle_and_profile_validation_end_to_end() {
        let dir = TempDir::new().unwrap();
        let db = Database::connect(&dir.path().join("helm.db")).await.unwrap();
        let (events, _) = broadcast::channel(64);
        let workers = WorkerManager::new(db.clone(), events.clone(), dir.path().to_path_buf(), "test".into())
            .await
            .unwrap();
        let watchers = FolderWatchManager::new(db.clone(), events.clone(), Arc::new(|| {}), workers.clone());
        let state = AppState {
            db: db.clone(),
            workers,
            watchers,
            events,
            data_dir: dir.path().to_path_buf(),
            web_dir: None,
            started_at: Instant::now(),
            version: "test".into(),
            login_limiter: auth::LoginRateLimiter::default(),
        backups: BackupCoordinator::default(),
        oidc_states: oidc::OidcStateStore::default(),
        auth_runtime: auth::AuthRuntime::default(),
        runtime: runtime::RuntimeContext::for_tests(dir.path()),
        };
        let app = build_router(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = reqwest::Client::new();

        // 1. Curated plugin registry listing + 1-click install / conflict / overwrite
        let reg: Vec<RegistryPluginStatus> = client
            .get(format!("{base}/api/v1/plugins/registry"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(reg.len(), 9);
        assert!(reg.iter().all(|r| !r.installed));

        let inst_resp = client
            .post(format!("{base}/api/v1/plugins/registry/size-codec-gate/install"))
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(inst_resp.status(), StatusCode::OK);
        let inst: InstallRegistryPluginResponse = inst_resp.json().await.unwrap();
        assert_eq!(inst.action, "installed");
        assert_eq!(inst.plugin.slug, "size-codec-gate");

        // Installing again without overwrite returns 409 Conflict
        let dup = client
            .post(format!("{base}/api/v1/plugins/registry/size-codec-gate/install"))
            .json(&json!({ "overwrite": false }))
            .send()
            .await
            .unwrap();
        assert_eq!(dup.status(), StatusCode::CONFLICT);

        // Overwrite updates cleanly
        let upd: InstallRegistryPluginResponse = client
            .post(format!("{base}/api/v1/plugins/registry/size-codec-gate/install"))
            .json(&json!({ "overwrite": true }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(upd.action, "updated");

        // Unknown registry slug returns 404
        let missing = client
            .post(format!("{base}/api/v1/plugins/registry/does-not-exist/install"))
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);

        // Registry status now reflects installed + matchesRegistryScript=true
        let reg_after: Vec<RegistryPluginStatus> = client
            .get(format!("{base}/api/v1/plugins/registry"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let scg = reg_after
            .iter()
            .find(|r| r.entry.slug == "size-codec-gate")
            .unwrap();
        assert!(scg.installed);
        assert!(scg.matches_registry_script);

        // 2. Flow bundle export & atomic import with nested sub-flow + missing-plugin warning
        let child_flow: FlowRecord = client
            .post(format!("{base}/api/v1/flows"))
            .json(&json!({
                "name": "Nested Leaf Stage",
                "description": "Runs lossless-audio-audit plugin",
                "graph": {
                    "nodes": [
                        {"id": "n1", "blockType": "input_file", "label": "In", "position": {"x": 0, "y": 0}, "config": {}},
                        {"id": "n2", "blockType": "external_plugin", "label": "Audit", "position": {"x": 200, "y": 0}, "config": {"pluginSlug": "lossless-audio-audit", "configJson": "{}"}}
                    ],
                    "edges": [{"id": "e1", "source": "n1", "sourceHandle": "out", "target": "n2", "targetHandle": "in"}]
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        let parent_flow: FlowRecord = client
            .post(format!("{base}/api/v1/flows"))
            .json(&json!({
                "name": "Parent Pipeline",
                "description": "Calls nested leaf",
                "graph": {
                    "nodes": [
                        {"id": "n1", "blockType": "input_file", "label": "In", "position": {"x": 0, "y": 0}, "config": {}},
                        {"id": "n2", "blockType": "sub_flow", "label": "Run Leaf", "position": {"x": 200, "y": 0}, "config": {"flowId": child_flow.id, "inputSource": "working"}}
                    ],
                    "edges": [{"id": "e1", "source": "n1", "sourceHandle": "out", "target": "n2", "targetHandle": "in"}]
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        let exported: FlowBundle = client
            .get(format!("{base}/api/v1/flows/{}/export", parent_flow.id))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(exported.schema_version, 1);
        assert_eq!(exported.kind, FLOW_BUNDLE_KIND);
        assert_eq!(exported.sub_flows.len(), 1);
        assert_eq!(exported.sub_flows[0].export_key, child_flow.id);

        // Import bundle back into the same server -> fresh UUIDs, remapped sub_flow reference, deduplicated names, missing-plugin warning
        let imported: ImportFlowBundleResponse = client
            .post(format!("{base}/api/v1/flows/import"))
            .json(&json!({ "bundle": exported }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_ne!(imported.primary_flow.id, parent_flow.id);
        assert_eq!(imported.primary_flow.name, "Parent Pipeline (Imported)");
        assert_eq!(imported.imported_sub_flows.len(), 1);
        let new_child_id = &imported.imported_sub_flows[0].id;
        assert_ne!(new_child_id, &child_flow.id);
        let remapped_refs = referenced_sub_flow_ids(&imported.primary_flow.graph);
        assert_eq!(remapped_refs, vec![new_child_id.clone()]);
        assert!(
            imported
                .warnings
                .iter()
                .any(|w| w.contains("lossless-audio-audit")),
            "expected missing plugin warning, got: {:?}",
            imported.warnings
        );

        // Invalid cyclic bundle is rejected atomically (0 flows added)
        let flows_before = db.list_flows().await.unwrap().len();
        let bad_bundle = json!({
            "bundle": {
                "schemaVersion": 1,
                "kind": "helm.flow_bundle",
                "exportedAt": "2026-12-10T00:00:00Z",
                "primaryFlow": {
                    "exportKey": "a",
                    "name": "Cyclic A",
                    "description": "",
                    "graph": {
                        "nodes": [
                            {"id": "n1", "blockType": "input_file", "label": "In", "position": {"x": 0, "y": 0}, "config": {}},
                            {"id": "n2", "blockType": "sub_flow", "label": "Call B", "position": {"x": 200, "y": 0}, "config": {"flowId": "b", "inputSource": "working"}}
                        ],
                        "edges": [{"id": "e1", "source": "n1", "sourceHandle": "out", "target": "n2", "targetHandle": "in"}]
                    }
                },
                "subFlows": [{
                    "exportKey": "b",
                    "name": "Cyclic B",
                    "description": "",
                    "graph": {
                        "nodes": [
                            {"id": "n1", "blockType": "input_file", "label": "In", "position": {"x": 0, "y": 0}, "config": {}},
                            {"id": "n2", "blockType": "sub_flow", "label": "Call A", "position": {"x": 200, "y": 0}, "config": {"flowId": "a", "inputSource": "working"}}
                        ],
                        "edges": [{"id": "e1", "source": "n1", "sourceHandle": "out", "target": "n2", "targetHandle": "in"}]
                    }
                }]
            }
        });
        let bad_imp = client
            .post(format!("{base}/api/v1/flows/import"))
            .json(&bad_bundle)
            .send()
            .await
            .unwrap();
        assert_eq!(bad_imp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(db.list_flows().await.unwrap().len(), flows_before);

        // 3. Profile presets & validation endpoint
        let presets: Vec<CuratedProfilePreset> = client
            .get(format!("{base}/api/v1/profiles/presets"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(presets.len(), 5);

        let val_ok: ValidateProfileResponse = client
            .post(format!("{base}/api/v1/profiles/validate"))
            .json(&json!({
                "schemaVersion": 1,
                "kind": "helm.profile",
                "name": "Custom HEVC",
                "exportedAt": "2026-12-10T00:00:00Z",
                "profile": {
                    "enabled": true,
                    "engine": "ffmpeg",
                    "targetCodec": "H265",
                    "targetContainer": ".MKV",
                    "hwAccel": "auto",
                    "quality": 23,
                    "preset": "medium",
                    "audioMode": "COPY",
                    "stripSubtitles": false,
                    "skipIfAlreadyTargetCodec": true,
                    "rejectIfLarger": true,
                    "durationTolerancePct": 2.0,
                    "extraArgs": [],
                    "handbrakePreset": null,
                    "mkvKeepLanguages": []
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(val_ok.profile.target_codec, "hevc");
        assert_eq!(val_ok.profile.target_container, "mkv");
        assert_eq!(val_ok.profile.audio_mode, "copy");

        // Invalid MKVToolNix + mp4 bundle rejected with 400
        let bad_prof = client
            .post(format!("{base}/api/v1/profiles/validate"))
            .json(&json!({
                "schemaVersion": 1,
                "kind": "helm.profile",
                "exportedAt": "2026-12-10T00:00:00Z",
                "profile": {
                    "enabled": true,
                    "engine": "mkvtoolnix",
                    "targetCodec": "copy",
                    "targetContainer": "mp4",
                    "hwAccel": "cpu",
                    "quality": 24,
                    "preset": "medium",
                    "audioMode": "copy",
                    "stripSubtitles": false,
                    "skipIfAlreadyTargetCodec": true,
                    "rejectIfLarger": false,
                    "durationTolerancePct": 2.0,
                    "extraArgs": [],
                    "handbrakePreset": null,
                    "mkvKeepLanguages": []
                }
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_prof.status(), StatusCode::BAD_REQUEST);

        server_task.abort();
    }

    #[tokio::test]
    async fn node_schedules_staged_auto_expiry_and_quarantine_end_to_end() {
        let dir = TempDir::new().unwrap();
        let media_dir = dir.path().join("media");
        let cache_dir = dir.path().join("cache");
        let quarantine_dir = dir.path().join("quarantine");
        std::fs::create_dir_all(&media_dir).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();
        std::fs::create_dir_all(&quarantine_dir).unwrap();

        let db = Database::connect(&dir.path().join("helm.db")).await.unwrap();
        let (events, _) = broadcast::channel(64);
        let workers = WorkerManager::new(
            db.clone(),
            events.clone(),
            dir.path().to_path_buf(),
            "test".into(),
        )
        .await
        .unwrap();
        let watchers = FolderWatchManager::new(db.clone(), events.clone(), Arc::new(|| {}), workers.clone());
        let state = AppState {
            db: db.clone(),
            workers: workers.clone(),
            watchers,
            events: events.clone(),
            data_dir: dir.path().to_path_buf(),
            web_dir: None,
            started_at: Instant::now(),
            version: "test".into(),
            login_limiter: auth::LoginRateLimiter::default(),
        backups: BackupCoordinator::default(),
        oidc_states: oidc::OidcStateStore::default(),
        auth_runtime: auth::AuthRuntime::default(),
        runtime: runtime::RuntimeContext::for_tests(dir.path()),
        };
        let app = build_router(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = reqwest::Client::new();

        let health: serde_json::Value = client.get(format!("{base}/health"))
            .send().await.unwrap().json().await.unwrap();
        assert!(health["serverScheduleSlot"].as_u64().unwrap() < 168);
        assert!(health["serverTimezone"].as_str().unwrap().starts_with("UTC"));
        let missing = client.post(format!("{base}/api/v1/files/missing/quarantine"))
            .send().await.unwrap();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);

        let node_url = format!("{base}/api/v1/nodes/{}", helm_worker::EMBEDDED_NODE_ID);
        for limits in [
            json!({"hourlySlots": vec![json!({"healthCheck": 0}); 168], "maxGpuJobs": 2, "scheduleDisabled": true}),
            json!({"relayDownloadMbps": 15, "relayUploadMbps": 5, "minFreeVramMb": 512}),
            json!({"transcodeGpu": 2, "transcodeCpu": 1, "healthCheck": 2}),
            json!({"relayUploadMbps": 0}),
        ] {
            client.patch(&node_url).json(&json!({"workerLimits": limits}))
                .send().await.unwrap().error_for_status().unwrap();
        }
        let limits = db.get_node(helm_worker::EMBEDDED_NODE_ID).await.unwrap().unwrap().worker_limits;
        assert!(limits.schedule_disabled);
        assert_eq!(limits.hourly_slots[167].health_check, Some(0));
        assert_eq!(limits.max_gpu_jobs, 2);
        for hours in [vec![json!({})], vec![json!({"healthCheckGpu":33}); 168]] {
            let response = client.patch(&node_url).json(&json!({"workerLimits":{"hourlySlots": hours}}))
                .send().await.unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }
        let settings = format!("{base}/api/v1/system/settings");
        let bad = client.put(&settings).json(&json!({"dispatch_paused":"false"})).send().await.unwrap();
        assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
        for paused in [true, false] {
            client.put(&settings).json(&json!({"dispatch_paused": paused})).send().await.unwrap()
                .error_for_status().unwrap();
            assert_eq!(db.get_setting("dispatch_paused").await.unwrap(), Some(json!(paused)));
        }
        assert_eq!(limits.transcode_gpu, 2);
        assert_eq!(limits.relay_download_mbps, 15);
        assert_eq!(limits.relay_upload_mbps, 0);
        assert_eq!(limits.min_free_vram_mb, 512);
        let invalid = client.patch(&node_url).json(&json!({"workerLimits": {"minFreeVramMb": -1}}))
            .send().await.unwrap();
        assert!(invalid.status().is_client_error());

        // 1. Per-node 7x24 schedule validation & persistence
        let bad_sched = client
            .patch(format!("{base}/api/v1/nodes/{}", helm_worker::EMBEDDED_NODE_ID))
            .json(&json!({ "schedule": [true, false] }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_sched.status(), StatusCode::BAD_REQUEST);

        let all_paused = vec![false; 168];
        let patched_node: NodeRecord = client
            .patch(format!("{base}/api/v1/nodes/{}", helm_worker::EMBEDDED_NODE_ID))
            .json(&json!({ "schedule": all_paused }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(patched_node.schedule.len(), 168);
        assert!(!helm_worker::is_within_schedule(&patched_node.schedule));

        // 2. Library validation for quarantine_dir & auto_quarantine_corrupted
        let bad_lib = client
            .post(format!("{base}/api/v1/libraries"))
            .json(&json!({
                "name": "Bad AutoQ",
                "sourcePaths": [media_dir.to_string_lossy()],
                "cacheDir": cache_dir.to_string_lossy(),
                "autoQuarantineCorrupted": true
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_lib.status(), StatusCode::BAD_REQUEST);

        let overlap_lib = client
            .post(format!("{base}/api/v1/libraries"))
            .json(&json!({
                "name": "Overlap Q",
                "sourcePaths": [media_dir.to_string_lossy()],
                "cacheDir": cache_dir.to_string_lossy(),
                "quarantineDir": cache_dir.to_string_lossy()
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(overlap_lib.status(), StatusCode::BAD_REQUEST);

        // Create valid library with Staged Auto-Expiry (1h, Reject) + Quarantine Dir
        let lib: Library = client
            .post(format!("{base}/api/v1/libraries"))
            .json(&json!({
                "name": "Movies",
                "sourcePaths": [media_dir.to_string_lossy()],
                "cacheDir": cache_dir.to_string_lossy(),
                "stagingMode": true,
                "stagingAutoExpireHours": 1,
                "stagingExpireAction": "reject",
                "quarantineDir": quarantine_dir.to_string_lossy(),
                "autoQuarantineCorrupted": true
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(lib.staging_auto_expire_hours, 1);
        assert_eq!(lib.staging_expire_action, StagingExpireAction::Reject);
        assert!(lib.auto_quarantine_corrupted);

        // 3. Staged Auto-Expiry (Reject) reclaims cache file & transitions to Skipped
        let src_a = media_dir.join("clip_a.mkv");
        let staged_cache_a = cache_dir.join("staged_a.mkv");
        std::fs::write(&src_a, b"original-a").unwrap();
        std::fs::write(&staged_cache_a, b"encoded-a").unwrap();
        let (file_a, _) = db
            .upsert_scanned_file(helm_db::UpsertScannedFile {
                library_id: lib.id.clone(),
                abs_path: src_a.to_string_lossy().to_string(),
                relative_path: "clip_a.mkv".into(),
                file_name: "clip_a.mkv".into(),
                extension: "mkv".into(),
                size_bytes: 10,
                mtime_ms: 1000,
                initial_status: FileStatus::Queued,
                initial_health_status: HealthStatus::Healthy,
                container: Some("matroska".into()),
                video_codec: Some("h264".into()),
                video_width: Some(1920),
                video_height: Some(1080),
                video_bit_depth: Some(8),
                hdr_format: None,
                audio_codecs: vec![],
                subtitle_codecs: vec![],
                duration_secs: Some(10.0),
                bitrate_bps: Some(1000),
                probe_json: None,
            })
            .await
            .unwrap();
        let staged_a_fp = helm_worker::staged_identity::compute_staged_fingerprint(&staged_cache_a)
            .await
            .unwrap();
        db.set_file_staged(
            &file_a.id,
            &staged_cache_a.to_string_lossy(),
            9,
            10,
            1000,
            &staged_a_fp.sha256,
            None,
        )
        .await
        .unwrap();
        // A preset transition must wait for review of outstanding candidates.
        let switched = client
            .patch(format!("{base}/api/v1/libraries/{}", lib.id))
            .json(&json!({
                "transcodeProfile": TranscodeProfile::bilingual_episode(),
                "stagingAutoExpireHours": 0
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(switched.status(), StatusCode::CONFLICT);
        // Backdate staged_at by 2 hours so it exceeds the 1-hour expiry threshold
        let two_hours_ago = (chrono::Utc::now() - chrono::Duration::hours(2)).to_rfc3339();
        db.set_file_staged_at(&file_a.id, &two_hours_ago)
            .await
            .unwrap();

        // Simulate a scan during a move (source absent before the DB records its new path).
        let lease = workers.acquire_file_lease(&file_a.id).await.unwrap();
        let parked = dir.path().join("parked.mkv");
        std::fs::rename(&src_a, &parked).unwrap();
        let scan = scanner::scan_library_with_workers(&db, &events, &lib, false, Some(&workers))
            .await.unwrap();
        assert_eq!(scan.removed, 0);
        let patch = client.patch(format!("{base}/api/v1/libraries/{}", lib.id))
            .json(&json!({ "quarantineDir": dir.path().join("other") }))
            .send().await.unwrap();
        assert_eq!(patch.status(), StatusCode::CONFLICT);
        assert_eq!(workers.process_expired_staged_files().await.unwrap(), 0);
        assert!(staged_cache_a.exists());
        std::fs::rename(&parked, &src_a).unwrap();
        drop(lease);

        let expired_count = workers.process_expired_staged_files().await.unwrap();
        assert_eq!(expired_count, 1);
        assert!(!staged_cache_a.exists(), "expired staged cache must be deleted");
        assert!(src_a.exists(), "auto-reject must leave original untouched");
        let after_a = db.get_file(&file_a.id).await.unwrap().unwrap();
        assert_eq!(after_a.status, FileStatus::Skipped);
        assert!(after_a.staged_at.is_none());

        // A directory in place of a cache file forces an unlink error even as root.
        std::fs::create_dir(&staged_cache_a).unwrap();
        db.set_file_staged(
            &file_a.id,
            &staged_cache_a.to_string_lossy(),
            9,
            10,
            1000,
            &"0".repeat(64),
            None,
        )
        .await
        .unwrap();
        assert_eq!(workers.process_expired_staged_files().await.unwrap(), 0);
        let rejected = workers.apply_staging_verdict(&file_a.id, false).await.unwrap();
        assert!(rejected.staged_cache_path.is_some());
        std::fs::remove_dir(&staged_cache_a).unwrap();
        std::fs::write(&staged_cache_a, b"retry").unwrap();
        assert_eq!(workers.cleanup_orphan_staged_cache_files().await.unwrap(), 1);
        assert!(!staged_cache_a.exists());
        assert!(db.get_file(&file_a.id).await.unwrap().unwrap().staged_cache_path.is_none());

        // Bulk decisions bind to a reviewed version, report partial failures and
        // release a cache slot without touching the source or historical job.
        let url = format!("{base}/api/v1/libraries/{}", lib.id);
        client
            .patch(&url)
            .json(&json!({"maxStagedFiles": 1, "minCacheFreeMib": 1}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        std::fs::write(&staged_cache_a, b"new-output").unwrap();
        let staged_new_fp = helm_worker::staged_identity::compute_staged_fingerprint(&staged_cache_a)
            .await
            .unwrap();
        db.set_file_staged_with_subtitles(
            &file_a.id,
            &staged_cache_a.to_string_lossy(),
            10,
            10,
            1000,
            &staged_new_fp.sha256,
            None,
            Some(&json!({"subtitles_only":true,"files":[
                {"name":"movie.eng.srt","text":"private","previous":vec![1u8;32]},
                {"name":"movie.jpn.srt","text":"private","previous":null}
            ]}).to_string()),
        )
        .await
        .unwrap();
        let preview_url = format!("{base}/api/v1/staging/preview");
        let stamp = db.get_file(&file_a.id).await.unwrap().unwrap().staged_at.unwrap();
        let preview: serde_json::Value = client.post(&preview_url)
            .json(&json!({(file_a.id.clone()):stamp})).send().await.unwrap()
            .error_for_status().unwrap().json().await.unwrap();
        assert_eq!(preview[&file_a.id], json!({"subtitlesOnly":true, "files":[
            {"name":"movie.eng.srt","action":"replace"}, {"name":"movie.jpn.srt","action":"create"}
        ]}));
        let stale = client.post(&preview_url).json(&json!({(file_a.id.clone()):"stale"}))
            .send().await.unwrap();
        assert_eq!(stale.status(), StatusCode::CONFLICT);
        let capacity = workers.staging_capacity().await.unwrap();
        assert_eq!(capacity[0].max_staged_files, 1);
        assert_eq!(capacity[0].min_cache_free_mib, 1);
        assert_eq!(capacity[0].staged, 1);
        assert!(capacity[0].blocked_reason.is_some());
        let moved = client
            .patch(&url)
            .json(&json!({"cacheDir": dir.path().join("another-cache")}))
            .send()
            .await
            .unwrap();
        assert_eq!(moved.status(), StatusCode::CONFLICT);

        let batch = format!("{base}/api/v1/files/bulk");
        // A selection made before staging cannot discard the newly staged output.
        for action in ["hold", "skip", "delete", "requeue"] {
            let response = client
                .post(&batch)
                .json(&json!({
                    "fileIds": [file_a.id], "action": action
                }))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::CONFLICT);
        }
        let file_url = format!("{base}/api/v1/files/{}", file_a.id);
        for request in [
            client.delete(&url),
            client
                .patch(&url)
                .json(&json!({"outputDir": dir.path().join("redirect")})),
            client.post(format!("{file_url}/requeue")),
            client.delete(&file_url),
        ] {
            assert_eq!(request.send().await.unwrap().status(), StatusCode::CONFLICT);
        }
        std::fs::write(&staged_cache_a, b"changed").unwrap();
        let changed: serde_json::Value = client
            .post(&batch)
            .json(&json!({
                "fileIds": [file_a.id], "action": "approve"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(changed["results"][0]["error"]
            .as_str()
            .unwrap()
            .contains("size changed"));
        assert_eq!(
            db.get_file(&file_a.id).await.unwrap().unwrap().status,
            FileStatus::Staged
        );
        let stale: serde_json::Value = client
            .post(&batch)
            .json(&json!({
                "fileIds": [file_a.id], "action": "reject",
                "expectedStagedAt": { (file_a.id.clone()): two_hours_ago }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(stale["affected"], 0);
        assert!(stale["results"][0]["error"]
            .as_str()
            .unwrap()
            .contains("changed"));
        assert!(staged_cache_a.exists());
        let lease = workers.acquire_file_lease(&file_a.id).await.unwrap();
        let busy: serde_json::Value = client
            .post(&batch)
            .json(&json!({
                "fileIds": [file_a.id], "action": "approve"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(busy["results"][0]["ok"], false);
        drop(lease);
        let verdicts: serde_json::Value = client
            .post(&batch)
            .json(&json!({
                "fileIds": ["missing", file_a.id, file_a.id], "action": "fail"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(verdicts["affected"], 1);
        assert_eq!(verdicts["results"].as_array().unwrap().len(), 2);
        assert_eq!(verdicts["results"][0]["ok"], false);
        assert_eq!(verdicts["results"][1]["status"], "error");
        assert_eq!(std::fs::read(&src_a).unwrap(), b"original-a");
        assert!(!staged_cache_a.exists());
        let failed = db.get_file(&file_a.id).await.unwrap().unwrap();
        assert!(failed.last_error.unwrap().contains("marked failed"));
        assert!(workers.staging_capacity().await.unwrap()[0]
            .blocked_reason
            .is_none());

        // 4. Staged Auto-Expiry (Approve) failure on changed source cleans up cache & marks Error
        client
            .patch(format!("{base}/api/v1/libraries/{}", lib.id))
            .json(&json!({ "stagingExpireAction": "approve" }))
            .send()
            .await
            .unwrap();
        let staged_cache_b = cache_dir.join("staged_b.mkv");
        std::fs::write(&staged_cache_b, b"not-a-valid-mkv").unwrap();
        let staged_b_fp = helm_worker::staged_identity::compute_staged_fingerprint(&staged_cache_b)
            .await
            .unwrap();
        db.set_file_staged(
            &file_a.id,
            &staged_cache_b.to_string_lossy(),
            15,
            999_999, // mismatched source size
            1000,
            &staged_b_fp.sha256,
            None,
        )
        .await
        .unwrap();
        db.set_file_staged_at(&file_a.id, &two_hours_ago)
            .await
            .unwrap();
        let failed_auto_approve = workers.process_expired_staged_files().await.unwrap();
        assert_eq!(failed_auto_approve, 1);
        assert!(!staged_cache_b.exists(), "stale cache must be removed on failed auto-approve");
        let after_fail = db.get_file(&file_a.id).await.unwrap().unwrap();
        assert_eq!(after_fail.status, FileStatus::Error);
        assert!(after_fail
            .last_error
            .as_deref()
            .unwrap_or("")
            .contains("Staged auto-approve"));

        // 5. Quarantine -> scanner preservation -> conflict guards -> Restore -> Delete Permanently
        let response = client
            .post(format!("{base}/api/v1/files/{}/quarantine", file_a.id))
            .json(&json!({ "reason": "Corrupted stream header" }))
            .send()
            .await
            .unwrap();
        let status = response.status();
        let body = response.text().await.unwrap();
        assert_eq!(status, StatusCode::OK, "{body}");
        let q_resp: MediaFile = serde_json::from_str(&body).unwrap();
        assert!(q_resp.quarantined_path.is_some());
        assert_eq!(q_resp.status, FileStatus::Hold);
        assert_eq!(q_resp.health_status, HealthStatus::Corrupted);
        assert!(!src_a.exists());
        assert!(std::path::Path::new(q_resp.quarantined_path.as_deref().unwrap()).exists());

        let delete_lib = client.delete(format!("{base}/api/v1/libraries/{}", lib.id))
            .send().await.unwrap();
        assert_eq!(delete_lib.status(), StatusCode::CONFLICT);

        // Cannot clear quarantine_dir while files remain quarantined
        let clear_q_dir = client
            .patch(format!("{base}/api/v1/libraries/{}", lib.id))
            .json(&json!({ "quarantineDir": null, "autoQuarantineCorrupted": false }))
            .send()
            .await
            .unwrap();
        assert_eq!(clear_q_dir.status(), StatusCode::CONFLICT);

        // Requeue and DB-only delete are blocked while quarantined
        let rq = client
            .post(format!("{base}/api/v1/files/{}/requeue", file_a.id))
            .send()
            .await
            .unwrap();
        assert_eq!(rq.status(), StatusCode::CONFLICT);
        let del_db = client
            .delete(format!("{base}/api/v1/files/{}", file_a.id))
            .send()
            .await
            .unwrap();
        assert_eq!(del_db.status(), StatusCode::CONFLICT);

        // Quarantined filter & dashboard count
        let q_list: PagedResult<MediaFile> = client
            .get(format!("{base}/api/v1/files?quarantined=true"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(q_list.total, 1);
        let dash: DashboardSummary = client
            .get(format!("{base}/api/v1/dashboard"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(dash.quarantined, 1);

        // Rescanning library MUST NOT prune quarantined DB row or re-index quarantine_dir
        let fresh_lib = db.get_library(&lib.id).await.unwrap().unwrap();
        let scan_res = scanner::scan_library(&db, &events, &fresh_lib, false)
            .await
            .unwrap();
        assert_eq!(scan_res.removed, 0);
        assert_eq!(scan_res.scanned, 0);
        assert!(db.get_file(&file_a.id).await.unwrap().is_some());

        std::fs::write(&src_a, b"replacement").unwrap();
        let conflict = client.post(format!("{base}/api/v1/files/{}/quarantine/restore", file_a.id))
            .send().await.unwrap();
        assert_eq!(conflict.status(), StatusCode::CONFLICT);
        assert_eq!(std::fs::read(&src_a).unwrap(), b"replacement");
        std::fs::remove_file(&src_a).unwrap();

        // Restore moves file back to original path into Hold + Unscanned
        let restored: MediaFile = client
            .post(format!("{base}/api/v1/files/{}/quarantine/restore", file_a.id))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(restored.quarantined_path.is_none());
        assert_eq!(restored.status, FileStatus::Hold);
        assert_eq!(restored.health_status, HealthStatus::Unscanned);
        assert!(src_a.exists());

        // Simulate process exit after a collision-safe publish, before the SQLite
        // success marker. Open a new pool and manager as a real restart would.
        let collision = quarantine_dir.join("clip_a.mkv");
        std::fs::write(&collision, b"unrelated").unwrap();
        let plan = helm_media::plan_quarantine(&src_a, "clip_a.mkv", &quarantine_dir)
            .await.unwrap();
        assert_ne!(plan.destination, collision);
        let journal = serde_json::to_string(&plan).unwrap();
        assert!(db.begin_quarantine_move(
            &file_a.id, plan.destination.to_str().unwrap(), Some("interrupted"), false, &journal,
        ).await.unwrap());
        plan.publish().unwrap();
        assert!(!src_a.exists());
        assert!(!db.delete_file_if_idle(&file_a.id, &file_a.abs_path).await.unwrap());
        assert!(workers.delete_quarantined_file_permanently(&file_a.id).await.is_err());
        let reopened = Database::connect(&dir.path().join("helm.db")).await.unwrap();
        let restarted = WorkerManager::new(
            reopened.clone(), events.clone(), dir.path().to_owned(), "test".into(),
        ).await.unwrap();
        assert!(reopened.pending_move_ids().await.unwrap().is_empty());
        let recovered = reopened.get_file(&file_a.id).await.unwrap().unwrap();
        assert_eq!(recovered.quarantined_path.as_deref(), plan.destination.to_str());
        assert_eq!(recovered.quarantine_reason.as_deref(), Some("interrupted"));
        assert_eq!(recovered.status, FileStatus::Hold);
        assert_eq!(std::fs::read(&collision).unwrap(), b"unrelated");
        assert_eq!(std::fs::read(&plan.destination).unwrap(), b"original-a");

        // Crash again after restore cleanup, before finalizing the row.
        let restore = helm_media::plan_restore(
            &plan.destination, &quarantine_dir, &src_a, &[media_dir.clone()],
        ).await.unwrap();
        let journal = serde_json::to_string(&restore).unwrap();
        assert!(reopened.begin_quarantine_move(
            &file_a.id, plan.destination.to_str().unwrap(), None, true, &journal,
        ).await.unwrap());
        restore.publish().unwrap();
        reopened.mark_move_published(&file_a.id, &journal).await.unwrap();
        restore.cleanup().unwrap();
        restarted.recover_quarantine_moves().await.unwrap();
        assert!(reopened.pending_move_ids().await.unwrap().is_empty());
        assert!(reopened.get_file(&file_a.id).await.unwrap().unwrap().quarantined_path.is_none());
        assert_eq!(std::fs::read(&src_a).unwrap(), b"original-a");

        // Re-quarantine and permanently delete from disk + DB
        let q2: MediaFile = client
            .post(format!("{base}/api/v1/files/{}/quarantine", file_a.id))
            .json(&json!({ "reason": "Confirmed bad" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let q2_path = PathBuf::from(q2.quarantined_path.unwrap());
        assert!(q2_path.exists());

        let del_q = client
            .delete(format!("{base}/api/v1/files/{}/quarantine", file_a.id))
            .send()
            .await
            .unwrap();
        assert_eq!(del_q.status(), StatusCode::OK);
        assert!(!q2_path.exists());
        assert!(db.get_file(&file_a.id).await.unwrap().is_none());

        server_task.abort();
    }

    #[test]
    fn backup_schedule_timing_computes_subdaily_daily_and_catchup() {
        use chrono::TimeZone;

        let now = Utc.with_ymd_and_hms(2026, 12, 14, 15, 0, 0).unwrap();

        // Disabled -> None
        let disabled = BackupScheduleConfig::default();
        assert!(phase4_routes::compute_next_scheduled_backup(
            &disabled,
            &BackupScheduleState::default(),
            now,
        )
        .is_none());

        // Sub-daily (every 6h) anchored on enabled_at -> +6h
        let subdaily = BackupScheduleConfig {
            enabled: true,
            interval_hours: 6,
            preferred_hour: 3,
            retention_count: 5,
        };
        let st_enabled = BackupScheduleState {
            enabled_at: Some(now.to_rfc3339()),
            ..Default::default()
        };
        let next_sub = phase4_routes::compute_next_scheduled_backup(&subdaily, &st_enabled, now)
            .expect("expected next run");
        assert_eq!(next_sub, now + chrono::Duration::hours(6));

        // Missed window catch-up after restart: last run was 30h ago on a daily schedule -> next <= now
        let daily = BackupScheduleConfig {
            enabled: true,
            interval_hours: 24,
            preferred_hour: 3,
            retention_count: 7,
        };
        let st_stale = BackupScheduleState {
            enabled_at: Some((now - chrono::Duration::days(5)).to_rfc3339()),
            last_run_at: Some((now - chrono::Duration::hours(48)).to_rfc3339()),
            ..Default::default()
        };
        let next_catchup = phase4_routes::compute_next_scheduled_backup(&daily, &st_stale, now)
            .expect("expected catchup run");
        assert!(
            next_catchup <= now,
            "missed daily window must be due immediately on restart"
        );
    }

    #[tokio::test]
    async fn scheduled_backups_revision_history_and_missing_templates_end_to_end() {
        let dir = TempDir::new().unwrap();
        let media_a = dir.path().join("media_a");
        let media_b = dir.path().join("media_b");
        let cache_a = dir.path().join("cache_a");
        let cache_a2 = dir.path().join("cache_a2");
        let cache_b = dir.path().join("cache_b");
        for d in [&media_a, &media_b, &cache_a, &cache_a2, &cache_b] {
            std::fs::create_dir_all(d).unwrap();
        }

        let db = Database::connect(&dir.path().join("helm.db")).await.unwrap();
        let (events, _) = broadcast::channel(64);
        let workers = WorkerManager::new(
            db.clone(),
            events.clone(),
            dir.path().to_path_buf(),
            "test".into(),
        )
        .await
        .unwrap();
        let watchers = FolderWatchManager::new(
            db.clone(),
            events.clone(),
            Arc::new(|| {}),
            workers.clone(),
        );
        let state = AppState {
            db: db.clone(),
            workers: workers.clone(),
            watchers,
            events: events.clone(),
            data_dir: dir.path().to_path_buf(),
            web_dir: None,
            started_at: Instant::now(),
            version: "test".into(),
            login_limiter: auth::LoginRateLimiter::default(),
            backups: BackupCoordinator::default(),
        oidc_states: oidc::OidcStateStore::default(),
        auth_runtime: auth::AuthRuntime::default(),
        runtime: runtime::RuntimeContext::for_tests(dir.path()),
        };
        let app = build_router(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = reqwest::Client::new();

        // ── 1. Missing Starter Templates Recovery (preserving edits & deletions) ──
        // Seed only the first 4 starter templates to simulate an upgraded installation.
        let all_starters = starter_flow_templates();
        assert_eq!(all_starters.len(), 9);
        let mut seeded_ids = Vec::new();
        for tpl in all_starters.iter().take(4) {
            let created = db
                .create_flow_with_options(
                    tpl.request.clone(),
                    Some(tpl.key.to_string()),
                    "Seeded starter template",
                )
                .await
                .unwrap();
            seeded_ids.push(created.id);
        }

        // Customize the first seeded template's description & graph node label, and only rename
        // the second template so we verify name/description-only edits also set modified=true.
        let mut edited_graph = all_starters[0].request.graph.clone();
        edited_graph.nodes[0].label = "My Custom Entry".into();
        client
            .patch(format!("{base}/api/v1/flows/{}", seeded_ids[0]))
            .json(&json!({
                "description": "Customized by user",
                "graph": edited_graph
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let old_stamp = db.get_flow(&seeded_ids[2]).await.unwrap().unwrap().updated_at;
        client
            .patch(format!("{base}/api/v1/flows/{}", seeded_ids[2]))
            .json(&json!({ "description": "Description-only edit", "expectedUpdatedAt": old_stamp }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        // A metadata-only edit leaves the graph version unchanged.
        let stale = client
            .patch(format!("{base}/api/v1/flows/{}", seeded_ids[2]))
            .json(&json!({ "description": "Stale edit", "expectedUpdatedAt": old_stamp }))
            .send().await.unwrap();
        assert_eq!(stale.status(), StatusCode::CONFLICT);
        assert_eq!(db.get_flow(&seeded_ids[2]).await.unwrap().unwrap().description, "Description-only edit");

        let tpl_statuses: Vec<FlowTemplateStatus> = client
            .get(format!("{base}/api/v1/flows/templates"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(tpl_statuses.len(), 9);
        assert_eq!(tpl_statuses.iter().filter(|t| t.installed).count(), 4);
        assert_eq!(tpl_statuses.iter().filter(|t| !t.installed).count(), 5);
        assert!(tpl_statuses[0].modified, "edited template must report modified=true");
        assert!(!tpl_statuses[1].modified);
        assert!(
            tpl_statuses[2].modified,
            "description-only edit on a keyed starter template must report modified=true"
        );

        // Unknown template key must return 400 Bad Request
        let bad_tpl = client
            .post(format!("{base}/api/v1/flows/templates/install"))
            .json(&json!({ "keys": ["nonexistent-template"] }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_tpl.status(), StatusCode::BAD_REQUEST);

        // Install a single missing template by stable key
        let one_install: InstallFlowTemplatesResponse = client
            .post(format!("{base}/api/v1/flows/templates/install"))
            .json(&json!({ "keys": ["hevc-quality-gated-vmaf"] }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(one_install.installed.len(), 1);
        assert_eq!(
            one_install.installed[0].template_key.as_deref(),
            Some("hevc-quality-gated-vmaf")
        );

        // Install all remaining missing templates (4 left); existing 5 skipped, user edits preserved!
        let all_install: InstallFlowTemplatesResponse = client
            .post(format!("{base}/api/v1/flows/templates/install"))
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(all_install.installed.len(), 4);
        assert_eq!(all_install.skipped_keys.len(), 5);

        let preserved: FlowRecord = client
            .get(format!("{base}/api/v1/flows/{}", seeded_ids[0]))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(preserved.description, "Customized by user");
        assert_eq!(preserved.graph.nodes[0].label, "My Custom Entry");

        // ── 2. Flow Revision History & Selective Single-Flow Rollback ──
        let flow_revs: Vec<ConfigRevisionRecord> = client
            .get(format!("{base}/api/v1/flows/{}/revisions", seeded_ids[0]))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(flow_revs.len(), 2, "expected initial Rev #1 + edited Rev #2");
        assert_eq!(flow_revs[0].revision, 2);
        assert_eq!(flow_revs[1].revision, 1);

        // Edit a second flow to prove restoring flow 0 does NOT revert flow 1
        client
            .patch(format!("{base}/api/v1/flows/{}", seeded_ids[1]))
            .json(&json!({ "name": "Unrelated Flow Rename" }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();

        let restored_flow: FlowRecord = client
            .post(format!("{base}/api/v1/flows/{}/revisions/1/restore", seeded_ids[0]))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(restored_flow.graph.nodes[0].label, "Input File");
        assert_eq!(restored_flow.description, all_starters[0].request.description);
        let flow_revs_after: Vec<ConfigRevisionRecord> = client
            .get(format!("{base}/api/v1/flows/{}/revisions", seeded_ids[0]))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(flow_revs_after.len(), 3);
        assert!(flow_revs_after[0].summary.contains("Restored from revision #1"));

        // Sibling flow must stay untouched
        let sibling_flow: FlowRecord = client
            .get(format!("{base}/api/v1/flows/{}", seeded_ids[1]))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(sibling_flow.name, "Unrelated Flow Rename");

        // Deleting a referenced sub-flow prevents restoring an older revision that referenced it
        let child_flow = db
            .create_flow(CreateFlowRequest {
                name: "Child Sub-Flow".into(),
                description: String::new(),
                is_template: false,
                graph: FlowGraph {
                    nodes: vec![
                        FlowNode {
                            id: "n1".into(),
                            block_type: "input_file".into(),
                            label: "Input".into(),
                            position: FlowPosition { x: 0.0, y: 0.0 },
                            config: serde_json::Map::new(),
                        },
                        FlowNode {
                            id: "n2".into(),
                            block_type: "stop_skip".into(),
                            label: "Skip".into(),
                            position: FlowPosition { x: 200.0, y: 0.0 },
                            config: serde_json::Map::new(),
                        },
                    ],
                    edges: vec![FlowEdge {
                        id: "e1".into(),
                        source: "n1".into(),
                        source_handle: "out".into(),
                        target: "n2".into(),
                        target_handle: "in".into(),
                    }],
                },
            })
            .await
            .unwrap();
        let mut sub_cfg = serde_json::Map::new();
        sub_cfg.insert("flowId".into(), json!(child_flow.id));
        let parent_flow = db
            .create_flow(CreateFlowRequest {
                name: "Parent Flow".into(),
                description: String::new(),
                is_template: false,
                graph: FlowGraph {
                    nodes: vec![
                        FlowNode {
                            id: "n1".into(),
                            block_type: "input_file".into(),
                            label: "Input".into(),
                            position: FlowPosition { x: 0.0, y: 0.0 },
                            config: serde_json::Map::new(),
                        },
                        FlowNode {
                            id: "n2".into(),
                            block_type: "sub_flow".into(),
                            label: "Call Child".into(),
                            position: FlowPosition { x: 200.0, y: 0.0 },
                            config: sub_cfg,
                        },
                    ],
                    edges: vec![FlowEdge {
                        id: "e1".into(),
                        source: "n1".into(),
                        source_handle: "out".into(),
                        target: "n2".into(),
                        target_handle: "in".into(),
                    }],
                },
            })
            .await
            .unwrap();
        // Remove sub_flow reference in Rev #2, then delete child_flow
        client
            .patch(format!("{base}/api/v1/flows/{}", parent_flow.id))
            .json(&json!({
                "graph": {
                    "nodes": [{ "id": "n1", "blockType": "input_file", "label": "Input", "position": { "x": 0, "y": 0 }, "config": {} }],
                    "edges": []
                }
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        client
            .delete(format!("{base}/api/v1/flows/{}", child_flow.id))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let broken_restore = client
            .post(format!("{base}/api/v1/flows/{}/revisions/1/restore", parent_flow.id))
            .send()
            .await
            .unwrap();
        assert_eq!(
            broken_restore.status(),
            StatusCode::BAD_REQUEST,
            "restoring a revision pointing to a deleted sub-flow must fail cleanly"
        );

        // Restoring a leaf flow to an earlier revision with in-place mkvpropedit must be rejected
        // when an existing caller references it via retry_sub_flow.
        let mut inplace_cfg = serde_json::Map::new();
        inplace_cfg.insert("editMode".into(), json!("in_place_source"));
        let leaf_flow = db
            .create_flow(CreateFlowRequest {
                name: "Leaf InPlace".into(),
                description: String::new(),
                is_template: false,
                graph: FlowGraph {
                    nodes: vec![
                        FlowNode {
                            id: "n1".into(),
                            block_type: "input_file".into(),
                            label: "Input".into(),
                            position: FlowPosition { x: 0.0, y: 0.0 },
                            config: serde_json::Map::new(),
                        },
                        FlowNode {
                            id: "n2".into(),
                            block_type: "mkvpropedit_edit".into(),
                            label: "MKV Edit".into(),
                            position: FlowPosition { x: 200.0, y: 0.0 },
                            config: inplace_cfg,
                        },
                    ],
                    edges: vec![FlowEdge {
                        id: "e1".into(),
                        source: "n1".into(),
                        source_handle: "out".into(),
                        target: "n2".into(),
                        target_handle: "in".into(),
                    }],
                },
            })
            .await
            .unwrap();
        // Switch leaf to working_copy in Rev #2, then attach a retry_sub_flow caller
        client
            .patch(format!("{base}/api/v1/flows/{}", leaf_flow.id))
            .json(&json!({
                "graph": {
                    "nodes": [
                        { "id": "n1", "blockType": "input_file", "label": "Input", "position": { "x": 0, "y": 0 }, "config": {} },
                        { "id": "n2", "blockType": "mkvpropedit_edit", "label": "MKV Edit", "position": { "x": 200, "y": 0 }, "config": { "editMode": "working_copy" } }
                    ],
                    "edges": [{ "id": "e1", "source": "n1", "sourceHandle": "out", "target": "n2", "targetHandle": "in" }]
                }
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let mut retry_cfg = serde_json::Map::new();
        retry_cfg.insert("flowId".into(), json!(leaf_flow.id));
        let _retry_caller = db
            .create_flow(CreateFlowRequest {
                name: "Retry Caller".into(),
                description: String::new(),
                is_template: false,
                graph: FlowGraph {
                    nodes: vec![
                        FlowNode {
                            id: "n1".into(),
                            block_type: "input_file".into(),
                            label: "Input".into(),
                            position: FlowPosition { x: 0.0, y: 0.0 },
                            config: serde_json::Map::new(),
                        },
                        FlowNode {
                            id: "n2".into(),
                            block_type: "retry_sub_flow".into(),
                            label: "Retry Leaf".into(),
                            position: FlowPosition { x: 200.0, y: 0.0 },
                            config: retry_cfg,
                        },
                    ],
                    edges: vec![FlowEdge {
                        id: "e1".into(),
                        source: "n1".into(),
                        source_handle: "out".into(),
                        target: "n2".into(),
                        target_handle: "in".into(),
                    }],
                },
            })
            .await
            .unwrap();
        let leaf_restore_conflict = client
            .post(format!("{base}/api/v1/flows/{}/revisions/1/restore", leaf_flow.id))
            .send()
            .await
            .unwrap();
        assert_eq!(
            leaf_restore_conflict.status(),
            StatusCode::BAD_REQUEST,
            "restoring a leaf flow into in_place_source while called by retry_sub_flow must be rejected"
        );

        // Fresh startup seeding runs once and never re-seeds after the user deletes every flow
        let fresh_dir = TempDir::new().unwrap();
        let fresh_db = Database::connect(&fresh_dir.path().join("fresh.db"))
            .await
            .unwrap();
        assert_eq!(seed_initial_starter_templates(&fresh_db).await.unwrap(), 9);
        for f in fresh_db.list_flows().await.unwrap() {
            fresh_db.delete_flow(&f.id).await.unwrap();
        }
        assert!(fresh_db.list_flows().await.unwrap().is_empty());
        assert_eq!(
            seed_initial_starter_templates(&fresh_db).await.unwrap(),
            0,
            "restarting after deleting every flow must not re-seed starter templates"
        );
        assert!(fresh_db.list_flows().await.unwrap().is_empty());

        // ── 3. Library Revision History, Selective Rollback & Validation Guards ──
        let lib_a: Library = client
            .post(format!("{base}/api/v1/libraries"))
            .json(&json!({
                "name": "Library Alpha",
                "sourcePaths": [media_a.to_string_lossy()],
                "cacheDir": cache_a.to_string_lossy(),
                "priority": 10
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let lib_b: Library = client
            .post(format!("{base}/api/v1/libraries"))
            .json(&json!({
                "name": "Library Beta",
                "sourcePaths": [media_b.to_string_lossy()],
                "cacheDir": cache_b.to_string_lossy(),
                "priority": 5
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        // Update both libraries
        client
            .patch(format!("{base}/api/v1/libraries/{}", lib_a.id))
            .json(&json!({ "name": "Library Alpha v2", "priority": 50, "cacheDir": cache_a2.to_string_lossy() }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        client
            .patch(format!("{base}/api/v1/libraries/{}", lib_b.id))
            .json(&json!({ "name": "Library Beta v2", "priority": 99 }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();

        let lib_a_revs: Vec<ConfigRevisionRecord> = client
            .get(format!("{base}/api/v1/libraries/{}/revisions", lib_a.id))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(lib_a_revs.len(), 2);
        assert_eq!(lib_a_revs[0].revision, 2);

        // Restore Library Alpha to Rev #1 -> Alpha reverts, Beta stays at v2 (priority 99)
        let restored_a: Library = client
            .post(format!("{base}/api/v1/libraries/{}/revisions/1/restore", lib_a.id))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(restored_a.name, "Library Alpha");
        assert_eq!(restored_a.priority, 10);
        assert_eq!(restored_a.cache_dir, cache_a.to_string_lossy());

        let beta_check: Library = client
            .get(format!("{base}/api/v1/libraries/{}", lib_b.id))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(beta_check.name, "Library Beta v2");
        assert_eq!(beta_check.priority, 99);

        // Rollback guard: if a staged file exists in Library Alpha, rolling back to Rev #2 (different cacheDir) must 409
        let clip_a = media_a.join("staged.mkv");
        let staged_out = cache_a.join("staged_out.mkv");
        std::fs::write(&clip_a, b"src").unwrap();
        std::fs::write(&staged_out, b"out").unwrap();
        let (f_a, _) = db
            .upsert_scanned_file(helm_db::UpsertScannedFile {
                library_id: lib_a.id.clone(),
                abs_path: clip_a.to_string_lossy().to_string(),
                relative_path: "staged.mkv".into(),
                file_name: "staged.mkv".into(),
                extension: "mkv".into(),
                size_bytes: 3,
                mtime_ms: 1000,
                initial_status: FileStatus::Queued,
                initial_health_status: HealthStatus::Healthy,
                container: Some("matroska".into()),
                video_codec: Some("h264".into()),
                video_width: Some(1920),
                video_height: Some(1080),
                video_bit_depth: Some(8),
                hdr_format: None,
                audio_codecs: vec![],
                subtitle_codecs: vec![],
                duration_secs: Some(5.0),
                bitrate_bps: Some(1000),
                probe_json: None,
            })
            .await
            .unwrap();
        let staged_out_fp = helm_worker::staged_identity::compute_staged_fingerprint(&staged_out)
            .await
            .unwrap();
        db.set_file_staged(
            &f_a.id,
            &staged_out.to_string_lossy(),
            3,
            3,
            1000,
            &staged_out_fp.sha256,
            None,
        )
        .await
        .unwrap();
        let blocked_lib_restore = client
            .post(format!("{base}/api/v1/libraries/{}/revisions/2/restore", lib_a.id))
            .send()
            .await
            .unwrap();
        assert_eq!(
            blocked_lib_restore.status(),
            StatusCode::CONFLICT,
            "restoring a library revision that changes cacheDir while staged files exist must return 409"
        );

        // ── 4. Scheduled Rotating Backups & Preservation of Manual Snapshots ──
        let bad_sched = client
            .put(format!("{base}/api/v1/system/backups/schedule"))
            .json(&json!({
                "enabled": true,
                "intervalHours": 0,
                "preferredHour": 3,
                "retentionCount": 5
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_sched.status(), StatusCode::BAD_REQUEST);

        // Enabling backup_schedule via generic PUT /api/v1/system/settings must initialize enabled_at
        client
            .put(format!("{base}/api/v1/system/settings"))
            .json(&json!({
                "backup_schedule": {
                    "enabled": true,
                    "intervalHours": 6,
                    "preferredHour": 4,
                    "retentionCount": 2
                }
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let via_settings: BackupScheduleStatus = client
            .get(format!("{base}/api/v1/system/backups/schedule"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(via_settings.config.enabled);
        assert!(
            via_settings.enabled_at.is_some(),
            "enabling via generic settings must persist enabled_at"
        );
        // Scheduler recheck under lock must skip when not yet due
        assert!(
            phase4_routes::execute_scheduled_backup(&state, true)
                .await
                .unwrap()
                .is_none(),
            "only_if_due=true must not run before next_run_at"
        );

        let saved_sched: BackupScheduleStatus = client
            .put(format!("{base}/api/v1/system/backups/schedule"))
            .json(&json!({
                "enabled": true,
                "intervalHours": 24,
                "preferredHour": 4,
                "retentionCount": 2
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(saved_sched.config.enabled);
        assert_eq!(saved_sched.config.retention_count, 2);
        assert!(saved_sched.next_run_at.is_some());

        // Create 1 manual backup first (must NEVER be pruned by scheduled rotation)
        let manual_resp: serde_json::Value = client
            .post(format!("{base}/api/v1/system/backup"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let manual_name = manual_resp["name"].as_str().unwrap().to_string();
        assert!(manual_name.starts_with("helm-"));

        // Run 3 scheduled backups with retentionCount=2 -> 3rd run prunes 1 oldest auto-*.db
        let r1: RunScheduledBackupResponse = client
            .post(format!("{base}/api/v1/system/backups/run-scheduled"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(r1.backup.name.starts_with("auto-"));
        assert!(r1.pruned_names.is_empty());

        let r2: RunScheduledBackupResponse = client
            .post(format!("{base}/api/v1/system/backups/run-scheduled"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(r2.pruned_names.is_empty());

        let r3: RunScheduledBackupResponse = client
            .post(format!("{base}/api/v1/system/backups/run-scheduled"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(r3.pruned_names.len(), 1);
        assert!(
            !r3.pruned_names.contains(&r3.backup.name),
            "just-created snapshot must never be pruned"
        );
        assert!(dir.path().join("backups").join(&r3.backup.name).is_file());
        assert_eq!(r3.status.scheduled_backup_count, 2);

        // Rapid same-second bursts with retentionCount=1 must ALWAYS preserve the just-created snapshot
        client
            .put(format!("{base}/api/v1/system/backups/schedule"))
            .json(&json!({
                "enabled": true,
                "intervalHours": 24,
                "preferredHour": 4,
                "retentionCount": 1
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        for _ in 0..3 {
            let burst: RunScheduledBackupResponse = client
                .post(format!("{base}/api/v1/system/backups/run-scheduled"))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert!(!burst.pruned_names.contains(&burst.backup.name));
            assert!(
                dir.path().join("backups").join(&burst.backup.name).is_file(),
                "committed backup {} must still exist on disk after retention=1 rotation",
                burst.backup.name
            );
            assert_eq!(burst.status.scheduled_backup_count, 1);
        }

        let all_backups: Vec<BackupRecord> = client
            .get(format!("{base}/api/v1/system/backups"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(
            all_backups.iter().any(|b| b.name == manual_name && b.kind == BackupKind::Manual),
            "manual snapshot must be preserved across scheduled backup rotation"
        );
        assert_eq!(
            all_backups
                .iter()
                .filter(|b| b.kind == BackupKind::Scheduled)
                .count(),
            1
        );

        server_task.abort();
    }

    #[tokio::test]
    async fn per_file_priority_track_filters_and_log_search_end_to_end() {
        let dir = TempDir::new().unwrap();
        let media_dir = dir.path().join("media");
        let cache_dir = dir.path().join("cache");
        std::fs::create_dir_all(&media_dir).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();

        let db = Database::connect(&dir.path().join("helm.db")).await.unwrap();
        let (events, _) = broadcast::channel(64);
        let workers = WorkerManager::new(
            db.clone(),
            events.clone(),
            dir.path().to_path_buf(),
            "test".into(),
        )
        .await
        .unwrap();
        let watchers = FolderWatchManager::new(
            db.clone(),
            events.clone(),
            Arc::new(|| {}),
            workers.clone(),
        );
        let state = AppState {
            db: db.clone(),
            workers: workers.clone(),
            watchers,
            events: events.clone(),
            data_dir: dir.path().to_path_buf(),
            web_dir: None,
            started_at: Instant::now(),
            version: "test".into(),
            login_limiter: auth::LoginRateLimiter::default(),
            backups: BackupCoordinator::default(),
        oidc_states: oidc::OidcStateStore::default(),
        auth_runtime: auth::AuthRuntime::default(),
        runtime: runtime::RuntimeContext::for_tests(dir.path()),
        };
        let app = build_router(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = reqwest::Client::new();

        let lib: Library = client
            .post(format!("{base}/api/v1/libraries"))
            .json(&json!({
                "name": "Anime & Movies",
                "sourcePaths": [media_dir.to_string_lossy()],
                "cacheDir": cache_dir.to_string_lossy()
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        let insert_with_probe = |name: &str, probe: serde_json::Value| {
            let db = db.clone();
            let lib_id = lib.id.clone();
            let p = media_dir.join(name);
            let name_s = name.to_string();
            async move {
                std::fs::write(&p, b"media").unwrap();
                db.upsert_scanned_file(helm_db::UpsertScannedFile {
                    library_id: lib_id,
                    abs_path: p.to_string_lossy().to_string(),
                    relative_path: name_s.clone(),
                    file_name: name_s,
                    extension: "mkv".into(),
                    size_bytes: 1000,
                    mtime_ms: 1000,
                    initial_status: FileStatus::Queued,
                    initial_health_status: HealthStatus::Queued,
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
                    probe_json: Some(probe),
                })
                .await
                .unwrap()
                .0
            }
        };

        let f_eng_cc = insert_with_probe(
            "a_eng_stereo_cc.mkv",
            json!({
                "streams": [
                    { "codec_type": "video", "closed_captions": 1 },
                    { "codec_type": "audio", "channels": 2, "tags": { "language": "en" } }
                ]
            }),
        )
        .await;
        let f_jpn_51 = insert_with_probe(
            "b_jpn_surround.mkv",
            json!({
                "streams": [
                    { "codec_type": "video", "closed_captions": 0 },
                    { "codec_type": "audio", "channels": 6, "tags": { "language": "jpn" } }
                ]
            }),
        )
        .await;
        let f_spa_71 = insert_with_probe(
            "c_spa_atmos.mkv",
            json!({
                "streams": [
                    { "codec_type": "video", "closed_captions": 0 },
                    { "codec_type": "audio", "channels": 8, "tags": { "language": "spa" } }
                ]
            }),
        )
        .await;

        // Track filters
        let by_lang: PagedResult<MediaFile> = client
            .get(format!("{base}/api/v1/files?audioLanguage=ja"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(by_lang.total, 1);
        assert_eq!(by_lang.items[0].id, f_jpn_51.id);

        let by_surround: PagedResult<MediaFile> = client
            .get(format!("{base}/api/v1/files?minAudioChannels=6"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(by_surround.total, 2);

        let by_stereo: PagedResult<MediaFile> = client
            .get(format!("{base}/api/v1/files?maxAudioChannels=2"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(by_stereo.total, 1);
        assert_eq!(by_stereo.items[0].id, f_eng_cc.id);

        let by_cc: PagedResult<MediaFile> = client
            .get(format!("{base}/api/v1/files?closedCaptions=true"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(by_cc.total, 1);
        assert_eq!(by_cc.items[0].id, f_eng_cc.id);

        // Per-file priority override: bump c_spa_atmos (+100), defer a_eng_stereo_cc (-100)
        let bumped: MediaFile = client
            .patch(format!("{base}/api/v1/files/{}/priority", f_spa_71.id))
            .json(&json!({ "action": "bump" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bumped.queue_priority, 100);
        let deferred: MediaFile = client
            .patch(format!("{base}/api/v1/files/{}/priority", f_eng_cc.id))
            .json(&json!({ "action": "defer" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(deferred.queue_priority, -100);

        // Preview order must match actual worker claim order: f_spa_71 -> f_jpn_51 -> f_eng_cc
        let preview: PagedResult<MediaFile> = client
            .get(format!("{base}/api/v1/files?sortBy=queue_order&status=queued"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let preview_ids: Vec<String> = preview.items.iter().map(|f| f.id.clone()).collect();
        assert_eq!(
            preview_ids,
            vec![f_spa_71.id.clone(), f_jpn_51.id.clone(), f_eng_cc.id.clone()]
        );

        let allowed = vec![(lib.id.clone(), lib.priority, QueueOrder::OldestFirst)];
        let claimed1 = db
            .claim_next_transcode_file_ordered(&allowed, &[])
            .await
            .unwrap()
            .unwrap();
        let claimed2 = db
            .claim_next_transcode_file_ordered(&allowed, &[])
            .await
            .unwrap()
            .unwrap();
        let claimed3 = db
            .claim_next_transcode_file_ordered(&allowed, &[])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            vec![claimed1.id, claimed2.id, claimed3.id],
            preview_ids
        );

        // Cross-job archived log search
        let j1_id = Uuid::new_v4().to_string();
        let j2_id = Uuid::new_v4().to_string();
        let mk_job = |id: &str, file: &MediaFile, status: JobStatus, err: Option<&str>| Job {
            id: id.into(),
            file_id: file.id.clone(),
            library_id: lib.id.clone(),
            file_name: file.file_name.clone(),
            job_type: JobType::Transcode,
            engine: MediaEngine::Ffmpeg,
            node_id: helm_worker::EMBEDDED_NODE_ID.into(),
            worker_slot: "gpu".into(),
            status,
            priority: 0,
            progress_pct: 100.0,
            fps: 0.0,
            speed: 0.0,
            eta_secs: None,
            current_step: "Done".into(),
            input_size_bytes: 1000,
            output_size_bytes: None,
            command_preview: None,
            started_at: Utc::now().to_rfc3339(),
            finished_at: Some(Utc::now().to_rfc3339()),
            report_path: Some(workers.report_path(id).to_string_lossy().to_string()),
            error_summary: err.map(str::to_string),
            quality_metrics: None,
        };
        db.insert_job(&mk_job(&j1_id, &f_spa_71, JobStatus::Failed, Some("NVENC session limit")))
            .await
            .unwrap();
        db.insert_job(&mk_job(&j2_id, &f_jpn_51, JobStatus::Completed, None))
            .await
            .unwrap();
        std::fs::write(
            workers.report_path(&j1_id),
            "line1 ok\n[hevc_nvenc] OpenEncodeSessionEx failed: out of memory\n",
        )
        .unwrap();
        std::fs::write(workers.report_path(&j2_id), "encoded cleanly\n").unwrap();

        let search_res: JobLogSearchResponse = client
            .get(format!("{base}/api/v1/jobs/search-logs?q=OpenEncodeSessionEx&status=failed"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(search_res.results.len(), 1);
        assert_eq!(search_res.results[0].job.id, j1_id);
        assert_eq!(search_res.results[0].matched_lines[0].line_number, 2);

        assert!(search_res.complete);

        // Tied timestamps force paging to use the job ID as a stable tie-breaker.
        let search_url = format!("{base}/api/v1/jobs/search-logs");
        for n in 1..=501 {
            let id = Uuid::from_u128(n).to_string();
            let mut archived = mk_job(&id, &f_jpn_51, JobStatus::Completed, None);
            archived.started_at = "2020-01-01T00:00:00Z".into();
            archived.file_name = "archived.mkv".into();
            let path = workers.report_path(&archived.id);
            archived.report_path = Some(path.to_string_lossy().into_owned());
            if n == 1 {
                let mut log = b"FirstMarker\n".to_vec();
                log.resize(3 * 1024 * 1024, b'x');
                log.extend_from_slice(b"EndMarker");
                std::fs::write(path, log).unwrap();
                archived.command_preview = Some("example --command-marker".into());
            } else {
                std::fs::write(path, "unrelated").unwrap();
            }
            db.insert_job(&archived).await.unwrap();
        }
        for term in ["firstmarker", "endmarker", "command-marker"] {
            let page: JobLogSearchResponse = client
                .get(&search_url)
                .query(&[
                    ("q", term),
                    ("libraryId", lib.id.as_str()),
                    ("jobType", "transcode"),
                    ("status", "completed"),
                ])
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(page.scanned_jobs, 502);
            assert!(page.complete);
            assert_eq!(page.results.len(), 1);
            assert_eq!(page.results[0].job.id, Uuid::from_u128(1).to_string());
            assert!(page.results[0].matched_lines[0]
                .text
                .to_ascii_lowercase()
                .contains(term));
        }

        let mut cursor = String::new();
        let mut ids = Vec::new();
        loop {
            let page: JobLogSearchResponse = client
                .get(&search_url)
                .query(&[
                    ("q", "archived.mkv"),
                    ("limit", "100"),
                    ("cursor", cursor.as_str()),
                ])
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            ids.extend(page.results.into_iter().map(|hit| hit.job.id));
            assert!(ids.len() <= 501);
            let Some(next) = page.next_cursor else {
                assert!(page.complete);
                break;
            };
            assert!(!page.complete);
            assert_ne!(cursor, next);
            cursor = next;
        }
        let expected: Vec<_> = (1..=501)
            .rev()
            .map(|n| Uuid::from_u128(n).to_string())
            .collect();
        assert_eq!(ids, expected);
        assert_eq!(
            client
                .get(&search_url)
                .query(&[("q", "x"), ("cursor", "bad")])
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );

        std::fs::remove_file(workers.report_path(&j2_id)).unwrap();
        let partial: JobLogSearchResponse = client
            .get(&search_url)
            .query(&[("q", "absent")])
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(!partial.complete && partial.results.is_empty() && partial.next_cursor.is_none());
        assert_eq!(partial.incomplete_jobs, 1);

        // Removing a file cascades its jobs. Even if a report still exists on
        // disk it must never become searchable again via directory enumeration.
        assert!(db.delete_file(&f_jpn_51.id).await.unwrap());
        assert!(workers.report_path(&expected[500]).exists());
        let deleted: JobLogSearchResponse = client
            .get(&search_url)
            .query(&[("q", "EndMarker")])
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(deleted.complete && deleted.results.is_empty());

        server_task.abort();
    }

    #[tokio::test]
    async fn bilingual_automation_review_and_overlap_guard() {
        let tmp = TempDir::new().unwrap();
        let media_dir = tmp.path().join("media");
        let cache_dir = tmp.path().join("cache");
        std::fs::create_dir_all(&media_dir).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();
        let clip_path = media_dir.join("sample.mkv");
        std::fs::write(&clip_path, b"not-even-encoded-skipped-by-var").unwrap();

        let db = Database::connect(&tmp.path().join("helm.db")).await.unwrap();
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
            runtime: crate::runtime::RuntimeContext::for_tests(tmp.path()),
            db: db.clone(),
            workers: workers.clone(),
            watchers: watchers.clone(),
            events: events_tx.clone(),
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
            axum::serve(listener, app).await.unwrap();
        });
        let base = format!("http://{addr}");
        let client = reqwest::Client::new();

        // 1. Set global variables via API
        let vars_res: GlobalVariablesPayload = client
            .put(format!("{base}/api/v1/system/variables"))
            .json(&json!({ "variables": { "mode": "nightly", "owner": "global" } }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(vars_res.variables.get("mode").map(String::as_str), Some("nightly"));

        // 2. Create paused library with library variable override + 1 file
        let lib: Library = client
            .post(format!("{base}/api/v1/libraries"))
            .json(&json!({
                "name": "Nightly Lib",
                "sourcePaths": [media_dir.to_string_lossy()],
                "cacheDir": cache_dir.to_string_lossy(),
                "paused": true,
                "healthCheckMode": "off",
                "variables": { "owner": "lib-override" }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(lib.variables.get("owner").map(String::as_str), Some("lib-override"));

        let (file, _) = db.upsert_scanned_file(helm_db::UpsertScannedFile {
            library_id: lib.id.clone(),
            abs_path: clip_path.to_string_lossy().into_owned(),
            relative_path: "sample.mkv".into(),
            file_name: "sample.mkv".into(),
            extension: "mkv".into(),
            size_bytes: 31,
            mtime_ms: 0,
            initial_status: FileStatus::Queued,
            initial_health_status: HealthStatus::Unscanned,
            container: Some("matroska".into()),
            video_codec: Some("h264".into()),
            video_width: Some(1920),
            video_height: Some(1080),
            video_bit_depth: Some(8),
            hdr_format: None,
            audio_codecs: vec!["aac".into()],
            subtitle_codecs: vec![],
            duration_secs: Some(10.0),
            bitrate_bps: Some(1000),
            probe_json: None,
        })
        .await
        .unwrap();

        // 3. Create a Flow that checks var.owner == "lib-override" and skips cleanly (works without FFmpeg!)
        let flow: FlowRecord = client
            .post(format!("{base}/api/v1/flows"))
            .json(&json!({
                "name": "Nightly Var Check",
                "description": "Tests variables in scheduled run_flow",
                "graph": {
                    "nodes": [
                        {"id": "in", "blockType": "input_file", "label": "Input", "position": {"x": 0, "y": 0}, "config": {}},
                        {"id": "cv", "blockType": "check_variable", "label": "Check Owner", "position": {"x": 200, "y": 0}, "config": {"key": "owner", "operator": "equals", "value": "lib-override"}},
                        {"id": "sk", "blockType": "stop_skip", "label": "Done", "position": {"x": 400, "y": 0}, "config": {"reason": "matched-{{var.mode}}-{{var.owner}}"}}
                    ],
                    "edges": [
                        {"id": "e1", "source": "in", "sourceHandle": "out", "target": "cv", "targetHandle": "in"},
                        {"id": "e2", "source": "cv", "sourceHandle": "true", "target": "sk", "targetHandle": "in"}
                    ]
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        // 4. Invalid cron expression must be rejected with 400
        let bad_cron = client
            .post(format!("{base}/api/v1/automations"))
            .json(&json!({
                "name": "Bad Cron",
                "triggerType": "cron",
                "triggerConfig": { "cron": "99 * * * *" },
                "actionType": "run_flow",
                "targetLibraryIds": [lib.id],
                "flowId": flow.id
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_cron.status(), StatusCode::BAD_REQUEST);

        // 5. Create valid cron run_flow automation targeting the embedded node with allowOverlap=false
        let auto: AutomationRecord = client
            .post(format!("{base}/api/v1/automations"))
            .json(&json!({
                "name": "Nightly Flow",
                "triggerType": "cron",
                "triggerConfig": { "cron": "0 3 * * *" },
                "actionType": "run_flow",
                "targetLibraryIds": [lib.id],
                "targetNodeIds": [helm_worker::EMBEDDED_NODE_ID],
                "flowId": flow.id,
                "actionConfig": { "fileScope": "queued" },
                "allowOverlap": false
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(auto.trigger_type, "cron");
        assert_eq!(auto.action_type, "run_flow");
        assert!(!auto.allow_overlap);

        // 6. Trigger via API -> creates a running AutomationRun; triggering again immediately while
        //    running must record a `skipped_overlap` run instead of overlapping!
        let run_url = format!("{base}/api/v1/automations/{}/run", auto.id);
        let trigger = async || {
            client
                .post(&run_url)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<serde_json::Value>()
                .await
                .unwrap()
        };
        let run1 = trigger().await;
        assert_eq!(run1["run"]["status"], "running");
        assert_eq!(run1["run"]["totalFiles"], 1);

        let run2 = trigger().await;
        assert_eq!(run2["run"]["status"], "skipped_overlap");

        // The automation carries its own Flow. Switch the paused library after enqueue
        // and before dispatch, then trigger the same automation again in bilingual mode.
        let library_url = format!("{base}/api/v1/libraries/{}", lib.id);
        client
            .patch(&library_url)
            .json(&json!({
                "transcodeProfile": TranscodeProfile::bilingual_episode(),
                "stagingMode": true,
                "stagingAutoExpireHours": 0
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let wait_for_run = async |run: &serde_json::Value| {
            let id = run["run"]["id"].as_str().unwrap();
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let runs: Vec<AutomationRunRecord> = client
                        .get(format!("{base}/api/v1/automations/{}/runs", auto.id))
                        .send()
                        .await
                        .unwrap()
                        .json()
                        .await
                        .unwrap();
                    if let Some(run) = runs
                        .into_iter()
                        .find(|r| r.id == id && r.finished_at.is_some())
                    {
                        break run;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .unwrap()
        };
        workers.start_background_loops();
        workers.notify_work();
        let first = wait_for_run(&run1).await;
        let second = wait_for_run(&trigger().await).await;
        for result in [first, second] {
            assert_eq!(result.status, "error");
            assert_eq!(result.failed_files, 1);
        }
        assert!(db
            .list_jobs(1, None, Some(&file.id))
            .await
            .unwrap()
            .is_empty());
        assert_eq!(
            db.get_file(&file.id).await.unwrap().unwrap().status,
            FileStatus::Queued
        );
        assert_eq!(
            std::fs::read(&clip_path).unwrap(),
            b"not-even-encoded-skipped-by-var"
        );

        // Restore the original profile. Normal Flow automations must still work.
        client
            .patch(&library_url)
            .json(&json!({ "transcodeProfile": lib.transcode_profile }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let allowed = wait_for_run(&trigger().await).await;
        assert_eq!(allowed.status, "ok");
        assert_eq!(allowed.skipped_files, 1);

        server_task.abort();
    }

    #[tokio::test]
    async fn cron_flow_automation_variables_and_overlap_guard_end_to_end() {
        let tmp = TempDir::new().unwrap();
        let media_dir = tmp.path().join("media");
        let cache_dir = tmp.path().join("cache");
        std::fs::create_dir_all(&media_dir).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();
        let clip_path = media_dir.join("sample.mkv");
        std::fs::write(&clip_path, b"not-even-encoded-skipped-by-var").unwrap();

        let db = Database::connect(&tmp.path().join("helm.db")).await.unwrap();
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
            db: db.clone(),
            workers: workers.clone(),
            watchers: watchers.clone(),
            events: events_tx.clone(),
            web_dir: None,
            data_dir: tmp.path().to_path_buf(),
            version: "test".into(),
            started_at: Instant::now(),
            login_limiter: auth::LoginRateLimiter::default(),
            backups: BackupCoordinator::default(),
        oidc_states: oidc::OidcStateStore::default(),
        auth_runtime: auth::AuthRuntime::default(),
        runtime: runtime::RuntimeContext::for_tests(tmp.path()),
        };
        let app = build_router(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let base = format!("http://{addr}");
        let client = reqwest::Client::new();

        // 1. Set global variables via API
        let vars_res: GlobalVariablesPayload = client
            .put(format!("{base}/api/v1/system/variables"))
            .json(&json!({ "variables": { "mode": "nightly", "owner": "global" } }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(vars_res.variables.get("mode").map(String::as_str), Some("nightly"));

        // 2. Create paused library with library variable override + 1 file
        let lib: Library = client
            .post(format!("{base}/api/v1/libraries"))
            .json(&json!({
                "name": "Nightly Lib",
                "sourcePaths": [media_dir.to_string_lossy()],
                "cacheDir": cache_dir.to_string_lossy(),
                "paused": true,
                "healthCheckMode": "off",
                "variables": { "owner": "lib-override" }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(lib.variables.get("owner").map(String::as_str), Some("lib-override"));

        db.upsert_scanned_file(helm_db::UpsertScannedFile {
            library_id: lib.id.clone(),
            abs_path: clip_path.to_string_lossy().into_owned(),
            relative_path: "sample.mkv".into(),
            file_name: "sample.mkv".into(),
            extension: "mkv".into(),
            size_bytes: 31,
            mtime_ms: 0,
            initial_status: FileStatus::Queued,
            initial_health_status: HealthStatus::Unscanned,
            container: Some("matroska".into()),
            video_codec: Some("h264".into()),
            video_width: Some(1920),
            video_height: Some(1080),
            video_bit_depth: Some(8),
            hdr_format: None,
            audio_codecs: vec!["aac".into()],
            subtitle_codecs: vec![],
            duration_secs: Some(10.0),
            bitrate_bps: Some(1000),
            probe_json: None,
        })
        .await
        .unwrap();

        // 3. Create a Flow that checks var.owner == "lib-override" and skips cleanly (works without FFmpeg!)
        let flow: FlowRecord = client
            .post(format!("{base}/api/v1/flows"))
            .json(&json!({
                "name": "Nightly Var Check",
                "description": "Tests variables in scheduled run_flow",
                "graph": {
                    "nodes": [
                        {"id": "in", "blockType": "input_file", "label": "Input", "position": {"x": 0, "y": 0}, "config": {}},
                        {"id": "cv", "blockType": "check_variable", "label": "Check Owner", "position": {"x": 200, "y": 0}, "config": {"key": "owner", "operator": "equals", "value": "lib-override"}},
                        {"id": "sk", "blockType": "stop_skip", "label": "Done", "position": {"x": 400, "y": 0}, "config": {"reason": "matched-{{var.mode}}-{{var.owner}}"}}
                    ],
                    "edges": [
                        {"id": "e1", "source": "in", "sourceHandle": "out", "target": "cv", "targetHandle": "in"},
                        {"id": "e2", "source": "cv", "sourceHandle": "true", "target": "sk", "targetHandle": "in"}
                    ]
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        // 4. Invalid cron expression must be rejected with 400
        let bad_cron = client
            .post(format!("{base}/api/v1/automations"))
            .json(&json!({
                "name": "Bad Cron",
                "triggerType": "cron",
                "triggerConfig": { "cron": "99 * * * *" },
                "actionType": "run_flow",
                "targetLibraryIds": [lib.id],
                "flowId": flow.id
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_cron.status(), StatusCode::BAD_REQUEST);

        // 5. Create a cron run_flow automation with unrestricted nodes with allowOverlap=false
        let auto: AutomationRecord = client
            .post(format!("{base}/api/v1/automations"))
            .json(&json!({
                "name": "Nightly Flow",
                "triggerType": "cron",
                "triggerConfig": { "cron": "0 3 * * *" },
                "actionType": "run_flow",
                "targetLibraryIds": [lib.id],
                "targetNodeIds": [],
                "flowId": flow.id,
                "actionConfig": { "fileScope": "queued", "payload":{"mode":"regular","crf":15} },
                "allowOverlap": false
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(auto.trigger_type, "cron");
        assert_eq!(auto.action_type, "run_flow");
        assert!(!auto.allow_overlap);

        let url = format!("{base}/api/v1/automations/{}/run", auto.id);
        for query in ["libraryId=unknown", "nodeId=unknown", "libraryId=", "nodId=other"] {
            let response = client.post(format!("{url}?{query}")).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }
        assert!(db.list_queued_automation_run_items(10).await.unwrap().is_empty());
        let settings = format!("{base}/api/v1/system/settings");
        client.put(&settings).json(&json!({"dispatch_paused": true})).send().await.unwrap()
            .error_for_status().unwrap();
        // 6. Trigger via API -> creates a running AutomationRun; triggering again immediately while
        //    running must record a `skipped_overlap` run instead of overlapping!
        for invalid in [json!({"targetNodeNames":["absent"]}), json!({"targetNodeIds": []}),
            json!({"libraryIds":null}), json!({"libraryIds":["unconfigured"]}), json!({"bypassWorkerLimits":true})] {
            let response = client.post(&url).json(&invalid).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }
        let embedded = db.get_node(helm_worker::EMBEDDED_NODE_ID).await.unwrap().unwrap();
        let run1: serde_json::Value = client.post(&url)
            .json(&json!({"libraryIds":[lib.id],"targetNodeNames":[embedded.name],
                "executeImmediately":true,"bypassWorkerLimits":true,"payload":{"mode":"override"}}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(run1["run"]["status"], "running");
        assert_eq!(run1["run"]["totalFiles"], 1);
        assert_eq!(run1["run"]["targetNodeIds"], json!([helm_worker::EMBEDDED_NODE_ID]));
        assert_eq!(run1["run"]["targetLibraryIds"], json!([lib.id]));
        assert!(db.get_automation(&auto.id).await.unwrap().unwrap().target_node_ids.is_empty());

        let run2: serde_json::Value = client
            .post(format!("{base}/api/v1/automations/{}/run", auto.id))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(run2["run"]["status"], "skipped_overlap");

        // 7. Start workers and wait for the dispatched automation item to complete on embedded node
        workers.start_background_loops();
        workers.notify_work();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let waiting = db.list_queued_automation_run_items(10).await.unwrap();
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].allowed_node_ids, [helm_worker::EMBEDDED_NODE_ID]);
        assert_eq!(waiting[0].launch_priority, 2);
        let mut snapshot = lib.clone();
        db.apply_automation_payload(&waiting[0].id, &mut snapshot).await.unwrap();
        assert_eq!(snapshot.variables["automation.payload.mode"], "override");
        assert_eq!(snapshot.variables["automation.payload.crf"], "15");
        assert_eq!(db.get_automation(&auto.id).await.unwrap().unwrap().action_config["payload"]["mode"], "regular");
        assert_eq!(db.clear_automation_history(&[waiting[0].run_id.clone()], false).await.unwrap(), 0);
        assert!(!db.delete_automation(&auto.id).await.unwrap());
        client.patch(format!("{base}/api/v1/nodes/{}", embedded.id))
            .json(&json!({"workerLimits":{"transcodeCpu":0,"transcodeGpu":0}}))
            .send().await.unwrap().error_for_status().unwrap();
        client.put(&settings).json(&json!({"dispatch_paused": false})).send().await.unwrap()
            .error_for_status().unwrap();
        let mut finished_ok = false;
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let runs: Vec<AutomationRunRecord> = client
                .get(format!("{base}/api/v1/automations/{}/runs", auto.id))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if runs.iter().any(|r| r.id == run1["run"]["id"].as_str().unwrap() && r.status == "ok" && r.skipped_files == 1) {
                finished_ok = true;
                break;
            }
        }
        assert!(finished_ok, "run_flow automation item should execute on embedded node and finalize automation_runs");
        let rows: Vec<serde_json::Value> = client.get(format!("{base}/api/v1/automation-runs/{}/items", waiting[0].run_id))
            .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["status"], "skipped");
        assert_eq!(rows[0]["file"], "sample.mkv");
        assert!(rows[0]["elapsedMs"].is_number());
        let job_id = rows[0]["jobId"].as_str().unwrap();
        let deleted: serde_json::Value = client.post(format!("{base}/api/v1/automation-runs/clear"))
            .json(&json!({"runIds":[waiting[0].run_id]})).send().await.unwrap().json().await.unwrap();
        assert_eq!(deleted["deleted"], 1);
        assert!(db.get_job(job_id).await.unwrap().is_some());

        // Metadata-only runs reuse the variable-and-skip Flow without a media job.
        client.patch(format!("{base}/api/v1/automations/{}", auto.id))
            .json(&json!({"actionConfig":{"executionMode":"per_node"}}))
            .send().await.unwrap().error_for_status().unwrap();
        let response: serde_json::Value = client.post(&url).send().await.unwrap()
            .error_for_status().unwrap().json().await.unwrap();
        let notification = &response["run"];
        assert_eq!(notification["completedFiles"], 1);
        let reports = db.automation_run_details(notification["id"].as_str().unwrap(), -1)
            .await.unwrap();
        assert_eq!(reports.len(), 1);
        assert!(reports[0]["jobId"].is_null());
        assert_eq!(reports[0]["node"], embedded.name);
        client.patch(format!("{base}/api/v1/nodes/{}", embedded.id))
            .json(&json!({"workerLimits":{"excludedLibraryIds":[lib.id]}}))
            .send().await.unwrap().error_for_status().unwrap();
        assert_eq!(client.post(&url).send().await.unwrap().status(), StatusCode::BAD_REQUEST);

        server_task.abort();
    }

    #[tokio::test]
    async fn gpu_health_node_tags_waiting_reasons_and_midflow_handoff_end_to_end() {
        let tmp = TempDir::new().unwrap();
        let media_dir = tmp.path().join("media");
        let cache_dir = tmp.path().join("cache");
        std::fs::create_dir_all(&media_dir).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();
        let clip_path = media_dir.join("tagged.mkv");
        std::fs::write(&clip_path, b"tagged-media-stub").unwrap();

        let db = Database::connect(&tmp.path().join("helm.db")).await.unwrap();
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
        auth_runtime: auth::AuthRuntime::default(),
        runtime: runtime::RuntimeContext::for_tests(tmp.path()),
        };
        let app = build_router(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let base = format!("http://{addr}");
        let client = reqwest::Client::new();

        // 1. Verify flow_requires_embedded_node_from allows remote leg before requireEmbedded handoff
        //    while enforcing embedded execution on the resumed leg!
        let handoff_flow: FlowRecord = client
            .post(format!("{base}/api/v1/flows"))
            .json(&json!({
                "name": "Tag Handoff Flow",
                "description": "Hands off mid-flow to node with tag 'finalizer'",
                "graph": {
                    "nodes": [
                        {"id": "in", "blockType": "input_file", "label": "Input", "position": {"x": 0, "y": 0}, "config": {}},
                        {"id": "sv", "blockType": "set_variable", "label": "Mark Leg 1", "position": {"x": 150, "y": 0}, "config": {"key": "leg1", "value": "done"}},
                        {"id": "ho", "blockType": "require_node_tag", "label": "Need Finalizer", "position": {"x": 300, "y": 0}, "config": {"tags": "finalizer", "requireEmbedded": true}},
                        {"id": "cv", "blockType": "check_variable", "label": "Verify Leg 1 Var", "position": {"x": 450, "y": 0}, "config": {"key": "leg1", "operator": "equals", "value": "done"}},
                        {"id": "sk", "blockType": "stop_skip", "label": "Finished", "position": {"x": 600, "y": 0}, "config": {"reason": "handoff-ok"}}
                    ],
                    "edges": [
                        {"id": "e1", "source": "in", "sourceHandle": "out", "target": "sv", "targetHandle": "in"},
                        {"id": "e2", "source": "sv", "sourceHandle": "out", "target": "ho", "targetHandle": "in"},
                        {"id": "e3", "source": "ho", "sourceHandle": "out", "target": "cv", "targetHandle": "in"},
                        {"id": "e4", "source": "cv", "sourceHandle": "true", "target": "sk", "targetHandle": "in"}
                    ]
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        // 2. Create library requiring node tag "intake" AND GPU thorough health checks
        let lib: Library = client
            .post(format!("{base}/api/v1/libraries"))
            .json(&json!({
                "name": "Tagged Lib",
                "sourcePaths": [media_dir.to_string_lossy()],
                "cacheDir": cache_dir.to_string_lossy(),
                "healthCheckMode": "thorough",
                "healthCheckGpu": true,
                "requiredNodeTags": ["intake"],
                "flowId": handoff_flow.id
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(lib.required_node_tags, vec!["intake".to_string()]);
        assert!(lib.health_check_gpu);

        let (inserted_file, _) = db
            .upsert_scanned_file(helm_db::UpsertScannedFile {
                library_id: lib.id.clone(),
                abs_path: clip_path.to_string_lossy().into_owned(),
                relative_path: "tagged.mkv".into(),
                file_name: "tagged.mkv".into(),
                extension: "mkv".into(),
                size_bytes: 17,
                mtime_ms: 1000,
                initial_status: FileStatus::Queued,
                initial_health_status: HealthStatus::Queued,
                container: Some("matroska".into()),
                video_codec: Some("h264".into()),
                video_width: Some(1920),
                video_height: Some(1080),
                video_bit_depth: Some(8),
                hdr_format: None,
                audio_codecs: vec!["aac".into()],
                subtitle_codecs: vec![],
                duration_secs: Some(10.0),
                bitrate_bps: Some(1000),
                probe_json: None,
            })
            .await
            .unwrap();

        // 3. Before tagging the embedded node, waiting_reasons must explain the missing 'intake' tag!
        let reasons: Vec<RoutingWaitingReason> = client
            .get(format!("{base}/api/v1/system/waiting-reasons"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(
            reasons.iter().any(|r| r.kind == "library_tags" && r.required_tags == vec!["intake"]),
            "expected library_tags waiting reason, got {reasons:?}"
        );

        // 4. Tag embedded node with 'intake' (NOT 'finalizer' yet) & start workers -> leg 1 runs,
        //    hits require_node_tag('finalizer'), and creates a waiting flow_handoff!
        let updated_node: NodeRecord = client
            .patch(format!("{base}/api/v1/nodes/{}", helm_worker::EMBEDDED_NODE_ID))
            .json(&json!({
                "tags": ["intake"],
                "workerLimits": { "healthCheckGpu": 0 }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(updated_node.tags, vec!["intake".to_string()]);

        workers.start_background_loops();
        workers.notify_work();

        let mut saw_handoff_reason = false;
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let r: Vec<RoutingWaitingReason> = client
                .get(format!("{base}/api/v1/system/waiting-reasons"))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if r.iter().any(|x| x.kind == "handoff" && x.required_tags == vec!["finalizer"])
                && r.iter().any(|x| x.kind == "gpu_health")
            {
                saw_handoff_reason = true;
                break;
            }
        }
        assert!(
            saw_handoff_reason,
            "expected both mid-flow handoff waiting reason and gpu_health waiting reason"
        );

        // Waiting handoffs have a pinned Flow even after the file returns to queued.
        let switch = client
            .patch(format!("{base}/api/v1/libraries/{}", lib.id))
            .json(&json!({
                "flowId": null,
                "transcodeProfile": TranscodeProfile::bilingual_episode(),
                "stagingMode": true,
                "stagingAutoExpireHours": 0
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(switch.status(), StatusCode::CONFLICT);

        // 5. Add 'finalizer' tag to embedded node -> waiting handoff resumes, preserves leg1='done',
        //    and finishes cleanly (FileStatus::Skipped)!
        client
            .patch(format!("{base}/api/v1/nodes/{}", helm_worker::EMBEDDED_NODE_ID))
            .json(&json!({ "tags": ["intake", "finalizer"] }))
            .send()
            .await
            .unwrap();

        let mut resumed_ok = false;
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let f = db.get_file(&inserted_file.id).await.unwrap().unwrap();
            if f.status == FileStatus::Skipped {
                resumed_ok = true;
                break;
            }
        }
        assert!(resumed_ok, "mid-flow handoff should resume and complete once matching node tag is available");

        server_task.abort();
    }

    #[tokio::test]
    async fn duplicates_hardlinks_vs_copies_historical_analytics_and_csv_end_to_end() {
        let tmp = TempDir::new().unwrap();
        let media_dir = tmp.path().join("media");
        let cache_dir = tmp.path().join("cache");
        std::fs::create_dir_all(&media_dir).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();

        // 1. Create a hardlink pair (same inode) + an exact independent copy + a same-title/duration different-codec file
        let f_orig = media_dir.join("Movie A.mkv");
        let f_link = media_dir.join("Movie A (hardlink).mkv");
        let f_copy = media_dir.join("Movie A Copy.mkv");
        let f_prop1 = media_dir.join("Show S01E01.mkv");
        let f_prop2 = media_dir.join("Show S01E01.mp4");
        let payload = vec![0x42u8; 24_000];
        std::fs::write(&f_orig, &payload).unwrap();
        std::fs::hard_link(&f_orig, &f_link).unwrap();
        std::fs::write(&f_copy, &payload).unwrap();
        std::fs::write(&f_prop1, vec![0x11u8; 10_000]).unwrap();
        std::fs::write(&f_prop2, vec![0x22u8; 6_000]).unwrap();

        let db = Database::connect(&tmp.path().join("helm.db")).await.unwrap();
        let (events_tx, _) = broadcast::channel::<LiveEvent>(128);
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
            db: db.clone(),
            workers,
            watchers,
            events: events_tx,
            web_dir: None,
            data_dir: tmp.path().to_path_buf(),
            version: "test".into(),
            started_at: Instant::now(),
            login_limiter: auth::LoginRateLimiter::default(),
            backups: BackupCoordinator::default(),
        oidc_states: oidc::OidcStateStore::default(),
        auth_runtime: auth::AuthRuntime::default(),
        runtime: runtime::RuntimeContext::for_tests(tmp.path()),
        };
        let app = build_router(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let base = format!("http://{addr}");
        let client = reqwest::Client::new();

        let lib: Library = client
            .post(format!("{base}/api/v1/libraries"))
            .json(&json!({
                "name": "Insight Lib",
                "sourcePaths": [media_dir.to_string_lossy()],
                "cacheDir": cache_dir.to_string_lossy(),
                "paused": true
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        let mut inserted_ids = Vec::new();
        for (path, ext, size, dur) in [
            (&f_orig, "mkv", 24_000i64, 120.0f64),
            (&f_link, "mkv", 24_000, 120.0),
            (&f_copy, "mkv", 24_000, 120.0),
            (&f_prop1, "mkv", 10_000, 300.0),
            (&f_prop2, "mp4", 6_000, 300.4),
        ] {
            let fname = path.file_name().unwrap().to_string_lossy().into_owned();
            let real_mtime_ms = metadata_mtime_ms(&std::fs::metadata(path).unwrap());
            let (rec, _) = db
                .upsert_scanned_file(helm_db::UpsertScannedFile {
                    library_id: lib.id.clone(),
                    abs_path: path.to_string_lossy().into_owned(),
                    relative_path: fname.clone(),
                    file_name: fname,
                    extension: ext.into(),
                    size_bytes: size,
                    mtime_ms: real_mtime_ms,
                    initial_status: FileStatus::Completed,
                    initial_health_status: HealthStatus::Healthy,
                    container: Some(ext.into()),
                    video_codec: Some("h264".into()),
                    video_width: Some(1920),
                    video_height: Some(1080),
                    video_bit_depth: Some(8),
                    hdr_format: None,
                    audio_codecs: vec!["aac".into()],
                    subtitle_codecs: vec![],
                    duration_secs: Some(dur),
                    bitrate_bps: Some(1000),
                    probe_json: None,
                })
                .await
                .unwrap();
            inserted_ids.push(rec.id);
        }

        // 2. Run read-only sampled duplicate scan
        let scan_res: DuplicateScanResult = client
            .post(format!("{base}/api/v1/duplicates/scan"))
            .json(&json!({ "mode": "sampled" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(scan_res.scanned_files, 5);
        assert_eq!(scan_res.hashed_files, 5);
        // Hardlinks (f_orig & f_link) MUST be separated into hardlink_groups with 0 reclaimable bytes!
        assert_eq!(scan_res.report.total_hardlink_groups, 1);
        assert_eq!(scan_res.report.hardlink_groups[0].reclaimable_bytes, 0);
        // Exact hash group contains f_orig, f_link, f_copy across 2 physical inodes -> 24_000 reclaimable!
        assert_eq!(scan_res.report.total_exact_duplicate_groups, 1);
        assert_eq!(scan_res.report.exact_hash_groups[0].reclaimable_bytes, 24_000);
        // Media property group catches Show S01E01.mkv + Show S01E01.mp4!
        assert_eq!(scan_res.report.total_property_duplicate_groups, 1);
        assert_eq!(scan_res.report.property_groups[0].reclaimable_bytes, 6_000);
        // Strictly read-only: all 5 files still exist on disk untouched
        assert!(f_orig.exists() && f_link.exists() && f_copy.exists() && f_prop1.exists() && f_prop2.exists());

        // 3. Insert completed + failed jobs and verify historical analytics + CSV export
        let now_iso = Utc::now().to_rfc3339();
        let j_ok = Job {
            id: Uuid::new_v4().to_string(),
            file_id: inserted_ids[0].clone(),
            library_id: lib.id.clone(),
            file_name: "Movie A.mkv".into(),
            job_type: JobType::Transcode,
            engine: MediaEngine::Ffmpeg,
            node_id: helm_worker::EMBEDDED_NODE_ID.into(),
            worker_slot: "gpu".into(),
            status: JobStatus::Completed,
            priority: 0,
            progress_pct: 100.0,
            fps: 60.0,
            speed: 2.0,
            eta_secs: Some(0.0),
            current_step: "Done".into(),
            input_size_bytes: 100_000,
            output_size_bytes: Some(40_000),
            command_preview: None,
            started_at: now_iso.clone(),
            finished_at: Some(now_iso.clone()),
            report_path: None,
            error_summary: None,
            quality_metrics: None,
        };
        let mut j_fail = j_ok.clone();
        j_fail.id = Uuid::new_v4().to_string();
        j_fail.status = JobStatus::Failed;
        j_fail.output_size_bytes = None;
        db.insert_job(&j_ok).await.unwrap();
        db.insert_job(&j_fail).await.unwrap();

        let analytics: AnalyticsSummary = client
            .get(format!("{base}/api/v1/analytics?range=7d"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(analytics.range, "7d");
        assert_eq!(analytics.jobs_in_range, 2);
        assert!((analytics.overall_success_rate_pct - 50.0).abs() < 0.1);
        assert_eq!(analytics.node_throughput.len(), 1);
        assert_eq!(analytics.attempted_savings_bytes, 60_000);
        assert_eq!(analytics.node_throughput[0].space_saved_bytes, 0);
        assert_eq!(analytics.history_series.len(), 1);
        assert_eq!(analytics.history_series[0].cumulative_saved_bytes, 0);

        let endpoint = format!("{base}/api/v1/stats/space-saved");
        let mut adjustment = json!({
            "eventId": "external-1", "libraryId": lib.id,
            "removedBytes": 100, "writtenBytes": 120
        });
        for _ in 0..2 {
            let res = client
                .post(&endpoint)
                .json(&adjustment)
                .send()
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::OK);
        }
        for (size, status) in [(121, StatusCode::CONFLICT), (-1, StatusCode::BAD_REQUEST)] {
            adjustment["writtenBytes"] = json!(size);
            let res = client
                .post(&endpoint)
                .json(&adjustment)
                .send()
                .await
                .unwrap();
            assert_eq!(res.status(), status);
        }
        let report: serde_json::Value = client
            .get(&endpoint)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(report["changes"], 1);
        assert_eq!(report["growthBytes"], 20);
        assert_eq!(report["spaceSavedBytes"], -20);
        assert_eq!(report["history"][0]["kind"], "adjustment");

        let csv_resp = client
            .get(format!("{base}/api/v1/analytics/export.csv?range=7d"))
            .send()
            .await
            .unwrap();
        assert_eq!(csv_resp.status(), StatusCode::OK);
        let csv_text = csv_resp.text().await.unwrap();
        assert!(csv_text.contains("# Daily Throughput & Space Saved"));
        assert!(csv_text.contains("0,20,-20,60000,"));
        assert!(csv_text.contains("Insight Lib"));

        // A retained event remains retryable after cleanup. New events still need a library.
        assert!(db.delete_library(&lib.id).await.unwrap());
        for (key, written, expected) in [
            ("external-1", 120, StatusCode::OK),
            ("external-1", 121, StatusCode::CONFLICT),
            ("external-2", 120, StatusCode::NOT_FOUND),
        ] {
            adjustment["eventId"] = json!(key);
            adjustment["writtenBytes"] = json!(written);
            let res = client
                .post(&endpoint)
                .json(&adjustment)
                .send()
                .await
                .unwrap();
            assert_eq!(res.status(), expected);
            if expected == StatusCode::OK {
                assert_eq!(
                    res.json::<serde_json::Value>().await.unwrap(),
                    json!({"eventId": "external-1", "spaceSavedBytes": -20})
                );
            }
        }
        let retained = db.storage_report(None, None, None, None).await.unwrap();
        assert_eq!((retained.changes, retained.space_saved_bytes), (1, -20));

        server_task.abort();
    }

    #[tokio::test]
    async fn oidc_sso_pkce_jwks_role_mapping_and_secret_protection_end_to_end() {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use base64::Engine as _;
        use ring::rand::SystemRandom;
        use ring::signature::{Ed25519KeyPair, KeyPair};
        use sha2::{Digest, Sha256};

        // 1. Spin up a real local mock OIDC IdP with an ephemeral Ed25519 signing keypair
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let keypair = Arc::new(Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap());
        let pub_x = URL_SAFE_NO_PAD.encode(keypair.public_key().as_ref());
        let kid = "test-ed25519-key-1".to_string();

        #[derive(Clone)]
        struct MockIdpState {
            issuer: String,
            pub_x: String,
            kid: String,
            keypair: Arc<Ed25519KeyPair>,
            expected_nonce: Arc<tokio::sync::Mutex<String>>,
            expected_challenge: Arc<tokio::sync::Mutex<String>>,
            expected_secret: String,
        }

        let idp_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let idp_addr = idp_listener.local_addr().unwrap();
        let idp_base = format!("http://{idp_addr}");

        let idp_state = MockIdpState {
            issuer: idp_base.clone(),
            pub_x,
            kid,
            keypair,
            expected_nonce: Arc::new(tokio::sync::Mutex::new(String::new())),
            expected_challenge: Arc::new(tokio::sync::Mutex::new(String::new())),
            expected_secret: "super-secret-client-42".into(),
        };

        let idp_router = Router::new()
            .route(
                "/.well-known/openid-configuration",
                get(|State(st): State<MockIdpState>| async move {
                    Json(json!({
                        "issuer": st.issuer,
                        "authorization_endpoint": format!("{}/authorize", st.issuer),
                        "token_endpoint": format!("{}/token", st.issuer),
                        "jwks_uri": format!("{}/jwks.json", st.issuer),
                    }))
                }),
            )
            .route(
                "/jwks.json",
                get(|State(st): State<MockIdpState>| async move {
                    Json(json!({
                        "keys": [{
                            "kty": "OKP",
                            "crv": "Ed25519",
                            "kid": st.kid,
                            "alg": "EdDSA",
                            "use": "sig",
                            "x": st.pub_x,
                        }]
                    }))
                }),
            )
            .route(
                "/token",
                post(
                    |State(st): State<MockIdpState>,
                     headers: axum::http::HeaderMap,
                     body: String| async move {
                        use base64::engine::general_purpose::STANDARD;
                        let params: HashMap<String, String> =
                            url::form_urlencoded::parse(body.as_bytes())
                                .into_owned()
                                .collect();
                        assert_eq!(params.get("code").map(String::as_str), Some("mock-code-123"));
                        // Discovery omitted token_endpoint_auth_methods_supported -> OIDC Core
                        // default is client_secret_basic (HTTP Basic auth, not form client_secret).
                        let auth_hdr = headers
                            .get(axum::http::header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                            .expect("client_secret_basic Authorization header");
                        let b64 = auth_hdr
                            .strip_prefix("Basic ")
                            .expect("Basic auth scheme");
                        let decoded = String::from_utf8(STANDARD.decode(b64).unwrap()).unwrap();
                        assert_eq!(decoded, format!("helm-test-client:{}", st.expected_secret));
                        assert!(
                            !params.contains_key("client_secret"),
                            "client_secret_basic must not duplicate client_secret in form body"
                        );
                        let verifier = params.get("code_verifier").expect("pkce code_verifier");
                        let computed = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
                        let expected_ch = st.expected_challenge.lock().await.clone();
                        assert_eq!(computed, expected_ch, "PKCE S256 challenge must match");

                        let nonce = st.expected_nonce.lock().await.clone();
                        let exp = (Utc::now() + chrono::Duration::minutes(10)).timestamp();
                        let header_b64 = URL_SAFE_NO_PAD.encode(
                            serde_json::to_vec(&json!({
                                "alg": "EdDSA",
                                "typ": "JWT",
                                "kid": st.kid,
                            }))
                            .unwrap(),
                        );
                        let payload_b64 = URL_SAFE_NO_PAD.encode(
                            serde_json::to_vec(&json!({
                                "iss": st.issuer,
                                "aud": "helm-test-client",
                                "sub": "idp-subject-999",
                                "nonce": nonce,
                                "exp": exp,
                                // Intentionally collide with local 'admin' username to verify anti-hijack
                                "preferred_username": "admin",
                                "email": "ops@example.test",
                                "email_verified": true,
                                "groups": ["media-operators"],
                            }))
                            .unwrap(),
                        );
                        let signing_input = format!("{header_b64}.{payload_b64}");
                        let sig = st.keypair.sign(signing_input.as_bytes());
                        let sig_b64 = URL_SAFE_NO_PAD.encode(sig.as_ref());
                        let id_token = format!("{signing_input}.{sig_b64}");
                        Json(json!({
                            "access_token": "mock-access",
                            "token_type": "Bearer",
                            "id_token": id_token,
                        }))
                    },
                ),
            )
            .with_state(idp_state.clone());

        let idp_task = tokio::spawn(async move {
            axum::serve(idp_listener, idp_router).await.unwrap();
        });

        // 2. Spin up Helm server
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::connect(&tmp.path().join("helm.db")).await.unwrap();
        let (events_tx, _) = broadcast::channel(64);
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
            db: db.clone(),
            workers,
            watchers,
            events: events_tx,
            data_dir: tmp.path().to_path_buf(),
            web_dir: None,
            started_at: Instant::now(),
            version: "test".into(),
            login_limiter: auth::LoginRateLimiter::default(),
            backups: BackupCoordinator::default(),
            oidc_states: oidc::OidcStateStore::default(),
            auth_runtime: auth::AuthRuntime::default(),
            runtime: runtime::RuntimeContext::for_tests(tmp.path()),
        };
        let app = build_router(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let server_task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();

        // Setup local break-glass admin account
        let setup_resp = client
            .post(format!("{base}/api/v1/auth/setup"))
            .json(&json!({ "username": "admin", "password": "LocalAdminPassword123!" }))
            .send()
            .await
            .unwrap();
        assert_eq!(setup_resp.status(), StatusCode::OK);
        let admin_cookie = setup_resp
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find_map(|s| s.split(';').next().map(str::to_string))
            .expect("admin session cookie");

        // Unauthenticated GET /auth/oidc/config must be blocked (401)
        let unauth_cfg = client
            .get(format!("{base}/api/v1/auth/oidc/config"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth_cfg.status(), StatusCode::UNAUTHORIZED);

        // Admin configures OIDC
        let cfg_resp = client
            .put(format!("{base}/api/v1/auth/oidc/config"))
            .header(header::COOKIE, &admin_cookie)
            .json(&json!({
                "enabled": true,
                "providerName": "Authentik",
                "issuerUrl": idp_base,
                "clientId": "helm-test-client",
                "clientSecret": "super-secret-client-42",
                "redirectUri": format!("{base}/api/v1/auth/oidc/callback"),
                "scopes": "openid email profile",
                "roleClaim": "groups",
                "adminGroups": ["helm-admins"],
                "operatorGroups": ["media-operators"],
                "defaultRole": "viewer",
                "autoProvisionUsers": true,
                "syncRoleOnLogin": true,
                "requireVerifiedEmail": true,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(cfg_resp.status(), StatusCode::OK);
        let cfg_view: OidcConfigView = cfg_resp.json().await.unwrap();
        assert!(cfg_view.enabled);
        assert!(cfg_view.has_client_secret);
        assert!(cfg_view.require_verified_email);
        assert_eq!(cfg_view.provider_name, "Authentik");

        // Public /auth/status advertises OIDC without revealing secrets
        let status_pub: AuthStatusResponse = client
            .get(format!("{base}/api/v1/auth/status"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(status_pub.oidc_enabled);
        assert_eq!(status_pub.oidc_provider_name.as_deref(), Some("Authentik"));

        // Start OIDC login flow -> capture redirect query & state cookie
        let login_resp = client
            .get(format!("{base}/api/v1/auth/oidc/login"))
            .send()
            .await
            .unwrap();
        assert_eq!(login_resp.status(), StatusCode::FOUND);
        let loc = login_resp
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap();
        let auth_url = url::Url::parse(loc).unwrap();
        let qmap: HashMap<String, String> = auth_url.query_pairs().into_owned().collect();
        let state_tok = qmap.get("state").cloned().expect("state param");
        let nonce_tok = qmap.get("nonce").cloned().expect("nonce param");
        let challenge_tok = qmap
            .get("code_challenge")
            .cloned()
            .expect("code_challenge param");
        assert_eq!(
            qmap.get("code_challenge_method").map(String::as_str),
            Some("S256")
        );
        *idp_state.expected_nonce.lock().await = nonce_tok;
        *idp_state.expected_challenge.lock().await = challenge_tok;

        let state_cookie = login_resp
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find_map(|s| s.split(';').next().map(str::to_string))
            .expect("helm_oidc_state cookie");

        // Mismatched state cookie must be rejected cleanly with oidc_error and no session cookie
        let bad_cb = client
            .get(format!(
                "{base}/api/v1/auth/oidc/callback?code=mock-code-123&state={state_tok}"
            ))
            .header(header::COOKIE, "helm_oidc_state=wrong-state")
            .send()
            .await
            .unwrap();
        assert_eq!(bad_cb.status(), StatusCode::FOUND);
        assert!(bad_cb
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap()
            .contains("oidc_error="));

        // Valid callback verifies EdDSA signature, PKCE, nonce, and auto-provisions without hijacking local 'admin'
        let ok_cb = client
            .get(format!(
                "{base}/api/v1/auth/oidc/callback?code=mock-code-123&state={state_tok}"
            ))
            .header(header::COOKIE, &state_cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(ok_cb.status(), StatusCode::FOUND);
        assert_eq!(
            ok_cb.headers().get(header::LOCATION).unwrap().to_str().unwrap(),
            "/"
        );
        let sso_session_cookie = ok_cb
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find(|s| s.starts_with("helm_session="))
            .and_then(|s| s.split(';').next().map(str::to_string))
            .expect("helm_session cookie from OIDC callback");

        let sso_status: AuthStatusResponse = client
            .get(format!("{base}/api/v1/auth/status"))
            .header(header::COOKIE, &sso_session_cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(sso_status.authenticated);
        let sso_user = sso_status.user.expect("authenticated SSO user");
        assert_eq!(
            sso_user.username, "admin-sso",
            "SSO user must not hijack existing local 'admin' account"
        );
        assert_eq!(sso_user.role, UserRole::Operator);

        // Operator SSO user cannot read admin-only OIDC config (403)
        let op_cfg = client
            .get(format!("{base}/api/v1/auth/oidc/config"))
            .header(header::COOKIE, &sso_session_cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(op_cfg.status(), StatusCode::FORBIDDEN);

        // SSO-only user cannot log in with local password
        let pw_attempt = client
            .post(format!("{base}/api/v1/auth/login"))
            .json(&json!({ "username": "admin-sso", "password": "!oidc-only" }))
            .send()
            .await
            .unwrap();
        assert_eq!(pw_attempt.status(), StatusCode::UNAUTHORIZED);

        // Changing issuerUrl without a new clientSecret must clear the stored secret
        let changed_resp: OidcConfigView = client
            .put(format!("{base}/api/v1/auth/oidc/config"))
            .header(header::COOKIE, &admin_cookie)
            .json(&json!({
                "enabled": false,
                "providerName": "Other",
                "issuerUrl": "https://other-idp.example.invalid",
                "clientId": "helm-test-client",
                "redirectUri": "",
                "scopes": "openid email profile",
                "roleClaim": "groups",
                "adminGroups": [],
                "operatorGroups": [],
                "defaultRole": "viewer",
                "autoProvisionUsers": true,
                "syncRoleOnLogin": true,
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(
            !changed_resp.has_client_secret,
            "Changing issuerUrl must clear previous clientSecret"
        );

        // Astra #1: Generic GET /api/v1/system/settings MUST NEVER expose `oidc_config` (neither to
        // admins nor to viewers / read-scoped keys), and PUT /system/settings must reject it.
        let read_key = db
            .create_api_key(
                CreateApiKeyRequest {
                    name: "viewer-key".into(),
                    scope: ApiKeyScope::Read,
                    expires_in_days: None,
                },
                None,
            )
            .await
            .unwrap();
        let settings_via_read: serde_json::Map<String, serde_json::Value> = client
            .get(format!("{base}/api/v1/system/settings"))
            .header("X-API-Key", &read_key.api_key)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(
            !settings_via_read.contains_key("oidc_config"),
            "GET /system/settings must never expose oidc_config"
        );
        let put_oidc_generic = client
            .put(format!("{base}/api/v1/system/settings"))
            .header(header::COOKIE, &admin_cookie)
            .json(&json!({ "oidc_config": { "enabled": true } }))
            .send()
            .await
            .unwrap();
        assert_eq!(put_oidc_generic.status(), StatusCode::BAD_REQUEST);

        // Astra #18: Non-loopback plain HTTP OIDC issuer URL must be rejected
        let insecure_oidc = client
            .put(format!("{base}/api/v1/auth/oidc/config"))
            .header(header::COOKIE, &admin_cookie)
            .json(&json!({
                "enabled": true,
                "providerName": "BadHTTP",
                "issuerUrl": "http://idp.example.com/o/helm",
                "clientId": "helm-client",
                "redirectUri": "",
                "scopes": "openid",
                "roleClaim": "groups",
                "adminGroups": [],
                "operatorGroups": [],
                "defaultRole": "viewer",
                "autoProvisionUsers": true,
                "syncRoleOnLogin": true,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(insecure_oidc.status(), StatusCode::BAD_REQUEST);

        // Astra #19: Scalar string group claim "Media Admin" must NOT match admin group "Admin"
        let role_cfg = OidcStoredConfig {
            role_claim: "groups".into(),
            admin_groups: vec!["Admin".into()],
            operator_groups: vec!["Media Admin".into()],
            default_role: UserRole::Viewer,
            ..Default::default()
        };
        assert_eq!(
            oidc::map_oidc_role(&role_cfg, &json!({ "groups": "Media Admin" })),
            UserRole::Operator
        );

        // Astra #5: Backup restore with include_auth=false must preserve live oidc_config & oidc_identities
        let backup_path = tmp.path().join("pre-restore-test.db");
        db.backup_to(&backup_path).await.unwrap();
        // Change live OIDC provider name AFTER taking backup, then restore with include_auth=false
        let mut live_cfg = db.get_oidc_config().await.unwrap();
        live_cfg.provider_name = "LivePreservedIdP".into();
        db.set_oidc_config(&live_cfg).await.unwrap();
        db.restore_from(&backup_path, false).await.unwrap();
        assert_eq!(
            db.get_oidc_config().await.unwrap().provider_name,
            "LivePreservedIdP",
            "include_auth=false restore must preserve live oidc_config"
        );

        // Astra #26: CSV formula injection neutralization
        assert_eq!(csv_escape("=cmd|' /C calc'!A0"), "'=cmd|' /C calc'!A0");
        assert_eq!(csv_escape(" +1+1"), "' +1+1");
        assert_eq!(csv_escape("@SUM(A1:A2)"), "'@SUM(A1:A2)");
        assert_eq!(csv_escape("-2+3"), "'-2+3");
        assert_eq!(csv_escape("Movies, 4K"), "\"Movies, 4K\"");

        server_task.abort();
        idp_task.abort();
    }

    #[tokio::test]
    async fn startup_auth_provisioning_recovery_temp_password_and_reserved_keys_end_to_end() {
        let tmp = TempDir::new().unwrap();
        let db = Database::connect(&tmp.path().join("helm.db")).await.unwrap();

        // 1. HELM_AUTH_MODE=required on empty DB must lock down protected endpoints immediately
        let secret1 = "test-signing-secret-alpha-0123456789";
        let startup_key = "hlm_key_startup_preconfigured_1234567890";
        let active_secret = auth::apply_startup_auth_config(
            &db,
            &auth::StartupAuthConfig {
                auth_mode: Some("required".into()),
                auth_secret: Some(secret1.into()),
                api_key: Some(startup_key.into()),
                api_key_name: Some("Deploy Key".into()),
                api_key_scope: Some("read".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(db.is_auth_enabled().await.unwrap());
        assert_eq!(db.count_users().await.unwrap(), 0);

        let (events_tx, _) = broadcast::channel(64);
        let workers = WorkerManager::new(
            db.clone(),
            events_tx.clone(),
            tmp.path().to_path_buf(),
            "0.1.0-test".into(),
        )
        .await
        .unwrap();
        let wake = workers.clone();
        let watchers = FolderWatchManager::new(
            db.clone(),
            events_tx.clone(),
            Arc::new(move || wake.notify_work()),
            workers.clone(),
        );
        let state = AppState {
            runtime: crate::runtime::RuntimeContext::for_tests(tmp.path()),
            db: db.clone(),
            workers: workers.clone(),
            watchers: watchers.clone(),
            events: events_tx.clone(),
            data_dir: tmp.path().to_path_buf(),
            web_dir: None,
            started_at: Instant::now(),
            version: "0.1.0-test".into(),
            login_limiter: auth::LoginRateLimiter::default(),
            backups: BackupCoordinator::default(),
            oidc_states: oidc::OidcStateStore::default(),
            auth_runtime: auth::AuthRuntime::with_signing_secret(active_secret),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let server_task = tokio::spawn(async move {
            axum::serve(listener, build_router(state)).await.unwrap();
        });
        let client = reqwest::Client::new();

        // Unauthenticated read is blocked even with 0 users when HELM_AUTH_MODE=required
        assert_eq!(
            client
                .get(format!("{base}/api/v1/dashboard"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        // Preconfigured startup read API key works immediately
        assert_eq!(
            client
                .get(format!("{base}/api/v1/dashboard"))
                .header("X-Api-Key", startup_key)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        // Read-scoped startup key cannot mutate
        assert_eq!(
            client
                .post(format!("{base}/api/v1/auth/users"))
                .header("X-Api-Key", startup_key)
                .json(&json!({ "username": "nope", "password": "password123", "role": "viewer" }))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );

        // 2. Seed initial admin password via startup config; verify signed cookie works & survives same secret
        auth::apply_startup_auth_config(
            &db,
            &auth::StartupAuthConfig {
                admin_username: Some("owner".into()),
                admin_password: Some("InitialSeedPass123!".into()),
                auth_secret: Some(secret1.into()),
                api_key: Some(startup_key.into()),
                api_key_name: Some("Deploy Key".into()),
                api_key_scope: Some("read".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let login_resp = client
            .post(format!("{base}/api/v1/auth/login"))
            .header(header::ORIGIN, &base)
            .json(&json!({ "username": "owner", "password": "InitialSeedPass123!" }))
            .send()
            .await
            .unwrap();
        assert_eq!(login_resp.status(), StatusCode::OK);
        let admin_cookie = login_resp
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        assert!(
            admin_cookie.contains('.'),
            "signed session cookie must include HMAC signature suffix"
        );

        // Change owner password; re-applying startup seed must NOT overwrite the changed password
        let ch_resp = client
            .post(format!("{base}/api/v1/auth/change-password"))
            .header(header::ORIGIN, &base)
            .header(header::COOKIE, &admin_cookie)
            .json(&json!({
                "currentPassword": "InitialSeedPass123!",
                "newPassword": "ChangedOwnerPass456!"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(ch_resp.status(), StatusCode::OK);

        auth::apply_startup_auth_config(
            &db,
            &auth::StartupAuthConfig {
                admin_username: Some("owner".into()),
                admin_password: Some("InitialSeedPass123!".into()),
                auth_secret: Some(secret1.into()),
                api_key: Some(startup_key.into()),
                api_key_name: Some("Deploy Key".into()),
                api_key_scope: Some("read".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        // Old seed password fails; changed password still works
        assert_eq!(
            client
                .post(format!("{base}/api/v1/auth/login"))
                .header(header::ORIGIN, &base)
                .json(&json!({ "username": "owner", "password": "InitialSeedPass123!" }))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            client
                .post(format!("{base}/api/v1/auth/login"))
                .header(header::ORIGIN, &base)
                .json(&json!({ "username": "owner", "password": "ChangedOwnerPass456!" }))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );

        // 3. Reserved internal node key names & env-managed key protection
        for bad_name in ["internal-node", "Embedded-Node", "internal:worker", "system:root"] {
            let bad_key = client
                .post(format!("{base}/api/v1/auth/api-keys"))
                .header(header::ORIGIN, &base)
                .header(header::COOKIE, &admin_cookie)
                .json(&json!({ "name": bad_name, "scope": "read" }))
                .send()
                .await
                .unwrap();
            assert_eq!(
                bad_key.status(),
                StatusCode::BAD_REQUEST,
                "reserved name '{bad_name}' must be rejected"
            );
        }
        let keys: Vec<ApiKeyRecord> = client
            .get(format!("{base}/api/v1/auth/api-keys"))
            .header(header::COOKIE, &admin_cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let env_key = keys.iter().find(|k| k.env_managed).expect("env-managed key");
        assert_eq!(
            client
                .patch(format!("{base}/api/v1/auth/api-keys/{}", env_key.id))
                .header(header::ORIGIN, &base)
                .header(header::COOKIE, &admin_cookie)
                .json(&json!({ "name": "Renamed Env Key" }))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            client
                .delete(format!("{base}/api/v1/auth/api-keys/{}", env_key.id))
                .header(header::ORIGIN, &base)
                .header(header::COOKIE, &admin_cookie)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );

        // 4. Create viewer, log in, issue admin temporary password -> revokes viewer session + forces password change
        let viewer: UserRecord = client
            .post(format!("{base}/api/v1/auth/users"))
            .header(header::ORIGIN, &base)
            .header(header::COOKIE, &admin_cookie)
            .json(&json!({ "username": "alice", "password": "AliceOldPassword1!", "role": "viewer" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let alice_login = client
            .post(format!("{base}/api/v1/auth/login"))
            .header(header::ORIGIN, &base)
            .json(&json!({ "username": "alice", "password": "AliceOldPassword1!" }))
            .send()
            .await
            .unwrap();
        assert_eq!(alice_login.status(), StatusCode::OK);
        let alice_old_cookie = alice_login
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();

        let reset_res: ResetUserPasswordResponse = client
            .post(format!("{base}/api/v1/auth/users/{}/reset-password", viewer.id))
            .header(header::ORIGIN, &base)
            .header(header::COOKIE, &admin_cookie)
            .json(&json!({ "requireChange": true }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(reset_res.must_change_password);
        assert!(reset_res.temporary_password.len() >= 16);

        // Old session revoked & old password rejected
        assert_eq!(
            client
                .get(format!("{base}/api/v1/dashboard"))
                .header(header::COOKIE, &alice_old_cookie)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            client
                .post(format!("{base}/api/v1/auth/login"))
                .header(header::ORIGIN, &base)
                .json(&json!({ "username": "alice", "password": "AliceOldPassword1!" }))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );

        // Sign in with temp password -> blocked from /dashboard until password changed
        let alice_temp_login = client
            .post(format!("{base}/api/v1/auth/login"))
            .header(header::ORIGIN, &base)
            .json(&json!({ "username": "alice", "password": reset_res.temporary_password }))
            .send()
            .await
            .unwrap();
        assert_eq!(alice_temp_login.status(), StatusCode::OK);
        let alice_temp_cookie = alice_temp_login
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        assert_eq!(
            client
                .get(format!("{base}/api/v1/dashboard"))
                .header(header::COOKIE, &alice_temp_cookie)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        // Self-service password change clears mustChangePassword and unlocks dashboard
        assert_eq!(
            client
                .post(format!("{base}/api/v1/auth/change-password"))
                .header(header::ORIGIN, &base)
                .header(header::COOKIE, &alice_temp_cookie)
                .json(&json!({
                    "currentPassword": reset_res.temporary_password,
                    "newPassword": "AliceBrandNewPass99!"
                }))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            client
                .get(format!("{base}/api/v1/dashboard"))
                .header(header::COOKIE, &alice_temp_cookie)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );

        // 5. Signing secret rotation revokes active sessions; HELM_RESET_ADMIN_PASSWORD recovers owner
        auth::apply_startup_auth_config(
            &db,
            &auth::StartupAuthConfig {
                auth_secret: Some("rotated-signing-secret-beta-9876543210".into()),
                admin_username: Some("owner".into()),
                reset_admin_password: Some("RecoveredAdminPass789!".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            client
                .get(format!("{base}/api/v1/dashboard"))
                .header(header::COOKIE, &alice_temp_cookie)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            client
                .post(format!("{base}/api/v1/auth/login"))
                .header(header::ORIGIN, &base)
                .json(&json!({ "username": "owner", "password": "RecoveredAdminPass789!" }))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );

        // Generic /system/settings never leaks auth_signing_secret_digest
        let settings_map = db.list_settings().await.unwrap();
        let filtered = filter_public_settings(settings_map);
        assert!(!filtered.contains_key("auth_signing_secret_digest"));
        assert!(!filtered.contains_key("sso_providers"));

        server_task.abort();
    }

    #[tokio::test]
    async fn multi_provider_sso_google_import_github_oauth_linking_and_last_method_protection() {
        use axum::Form;
        use std::collections::BTreeMap;

        // 1. Start a local mock GitHub OAuth 2.0 server (token + /api/user + /api/user/emails)
        let gh_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gh_addr = gh_listener.local_addr().unwrap();
        let gh_base = format!("http://{gh_addr}");

        let gh_router = Router::new()
            .route(
                "/login/oauth/access_token",
                post(|Form(params): Form<HashMap<String, String>>| async move {
                    let code = params.get("code").cloned().unwrap_or_default();
                    if code == "gh-code-alice" {
                        Json(json!({ "access_token": "gh_tok_alice", "token_type": "bearer" }))
                    } else if code == "gh-code-bob" {
                        Json(json!({ "access_token": "gh_tok_bob", "token_type": "bearer" }))
                    } else {
                        Json(json!({ "error": "bad_verification_code" }))
                    }
                }),
            )
            .route(
                "/api/user",
                get(|headers: HeaderMap| async move {
                    let auth = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if auth == "Bearer gh_tok_alice" {
                        Json(json!({ "id": 7701, "login": "alice-gh", "name": "Alice GH", "email": null }))
                    } else {
                        Json(json!({ "id": 7702, "login": "bob-gh", "name": "Bob GH", "email": "bob@example.test" }))
                    }
                }),
            )
            .route(
                "/api/user/emails",
                get(|headers: HeaderMap| async move {
                    let auth = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if auth == "Bearer gh_tok_alice" {
                        Json(json!([
                            { "email": "alice@example.test", "primary": true, "verified": true }
                        ]))
                    } else {
                        Json(json!([
                            { "email": "bob@example.test", "primary": true, "verified": true }
                        ]))
                    }
                }),
            );
        let gh_task = tokio::spawn(async move {
            axum::serve(gh_listener, gh_router).await.unwrap();
        });

        // 2. Start Helm server with an env-managed Microsoft Entra provider
        let tmp = TempDir::new().unwrap();
        let db = Database::connect(&tmp.path().join("helm.db")).await.unwrap();
        let mut env_providers = BTreeMap::new();
        let mut entra_env = SsoProviderStoredConfig::default_for("entra", SsoProviderKind::Entra);
        entra_env.enabled = true;
        entra_env.allow_new_signins = true;
        entra_env.tenant_id = "contoso-tenant-guid".into();
        entra_env.client_id = "entra-env-client".into();
        entra_env.client_secret = "entra-env-secret".into();
        env_providers.insert("entra".to_string(), entra_env);

        let (events_tx, _) = broadcast::channel(64);
        let workers = WorkerManager::new(
            db.clone(),
            events_tx.clone(),
            tmp.path().to_path_buf(),
            "0.1.0-test".into(),
        )
        .await
        .unwrap();
        let wake = workers.clone();
        let watchers = FolderWatchManager::new(
            db.clone(),
            events_tx.clone(),
            Arc::new(move || wake.notify_work()),
            workers.clone(),
        );
        let state = AppState {
            runtime: crate::runtime::RuntimeContext::for_tests(tmp.path()),
            db: db.clone(),
            workers,
            watchers,
            events: events_tx,
            data_dir: tmp.path().to_path_buf(),
            web_dir: None,
            started_at: Instant::now(),
            version: "0.1.0-test".into(),
            login_limiter: auth::LoginRateLimiter::default(),
            backups: BackupCoordinator::default(),
            oidc_states: oidc::OidcStateStore::default(),
            auth_runtime: auth::AuthRuntime::with_startup(None, env_providers),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let server_task = tokio::spawn(async move {
            axum::serve(listener, build_router(state)).await.unwrap();
        });
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();

        // Setup initial admin
        let setup = client
            .post(format!("{base}/api/v1/auth/setup"))
            .header(header::ORIGIN, &base)
            .json(&json!({ "username": "owner", "password": "OwnerPassword123!" }))
            .send()
            .await
            .unwrap();
        assert_eq!(setup.status(), StatusCode::OK);
        let admin_cookie = setup
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();

        // 3. Verify env-managed Entra provider is surfaced as read-only and rejects edits (409)
        let providers: Vec<SsoProviderView> = client
            .get(format!("{base}/api/v1/auth/sso/providers"))
            .header(header::COOKIE, &admin_cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let entra_view = providers.iter().find(|p| p.id == "entra").unwrap();
        assert!(entra_view.env_managed);
        assert_eq!(
            entra_view.effective_issuer_url,
            "https://login.microsoftonline.com/contoso-tenant-guid/v2.0"
        );
        assert_eq!(
            client
                .put(format!("{base}/api/v1/auth/sso/providers/entra"))
                .header(header::ORIGIN, &base)
                .header(header::COOKIE, &admin_cookie)
                .json(&json!({ "enabled": false }))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );

        // 4. Google OAuth JSON import detects mismatched callback URL and warns, then imports matched JSON
        let bad_google: GoogleOAuthImportResponse = client
            .post(format!("{base}/api/v1/auth/sso/providers/google/import-json"))
            .header(header::ORIGIN, &base)
            .header(header::COOKIE, &admin_cookie)
            .json(&json!({
                "credentialsJson": {
                    "web": {
                        "client_id": "google-client-123.apps.googleusercontent.com",
                        "client_secret": "GOCSPX-secret-value",
                        "redirect_uris": ["https://wrong.example.com/callback"]
                    }
                },
                "apply": false
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(!bad_google.callback_matched);
        assert!(!bad_google.warnings.is_empty());

        let expected_google_cb = format!("{base}/api/v1/auth/sso/google/callback");
        let good_google: GoogleOAuthImportResponse = client
            .post(format!("{base}/api/v1/auth/sso/providers/google/import-json"))
            .header(header::ORIGIN, &base)
            .header(header::COOKIE, &admin_cookie)
            .json(&json!({
                "credentialsJson": {
                    "web": {
                        "client_id": "google-client-123.apps.googleusercontent.com",
                        "client_secret": "GOCSPX-secret-value",
                        "redirect_uris": [expected_google_cb]
                    }
                },
                "apply": true
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(good_google.callback_matched);
        assert!(good_google.applied);
        assert!(good_google.provider.unwrap().has_client_secret);

        // Enable Google with allowNewSignins=false -> hidden from public login choices while Entra stays visible
        assert_eq!(
            client
                .put(format!("{base}/api/v1/auth/sso/providers/google"))
                .header(header::ORIGIN, &base)
                .header(header::COOKIE, &admin_cookie)
                .json(&json!({ "enabled": true, "allowNewSignins": false }))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        let pub_providers: Vec<PublicSsoProvider> = client
            .get(format!("{base}/api/v1/auth/sso/providers/public"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(pub_providers.iter().any(|p| p.id == "entra"));
        assert!(!pub_providers.iter().any(|p| p.id == "google"));
        assert_eq!(
            client
                .post(format!("{base}/api/v1/auth/sso/google/login"))
                .header(header::ORIGIN, &base)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );

        // 5. Configure GitHub OAuth pointing at mock server + create SSO-only viewer bound to alice@example.test
        let gh_save = client
            .put(format!("{base}/api/v1/auth/sso/providers/github"))
            .header(header::ORIGIN, &base)
            .header(header::COOKIE, &admin_cookie)
            .json(&json!({
                "enabled": true,
                "allowNewSignins": true,
                "issuerUrl": gh_base,
                "apiBaseUrl": format!("{gh_base}/api"),
                "clientId": "gh-client-id",
                "clientSecret": "gh-client-secret",
                "redirectUri": format!("{base}/api/v1/auth/sso/github/callback"),
                "autoProvisionUsers": false,
                "requireVerifiedEmail": true
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(gh_save.status(), StatusCode::OK);

        let alice: UserRecord = client
            .post(format!("{base}/api/v1/auth/users"))
            .header(header::ORIGIN, &base)
            .header(header::COOKIE, &admin_cookie)
            .json(&json!({
                "username": "alice",
                "role": "viewer",
                "passwordLoginEnabled": false,
                "ssoOnly": true,
                "ssoAssignments": [{ "providerId": "github", "email": "alice@example.test" }]
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(alice.sso_only);

        // Sign in as Alice via GitHub OAuth -> fulfills pending assignment and signs into existing `alice` account!
        let gh_login = client
            .get(format!("{base}/api/v1/auth/sso/github/login"))
            .send()
            .await
            .unwrap();
        assert_eq!(gh_login.status(), StatusCode::FOUND);
        let gh_loc = gh_login
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap();
        let gh_q: HashMap<String, String> = url::Url::parse(gh_loc)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect();
        let gh_state = gh_q.get("state").unwrap().clone();
        let gh_state_cookie = gh_login
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();

        let gh_cb = client
            .get(format!(
                "{base}/api/v1/auth/sso/github/callback?code=gh-code-alice&state={gh_state}"
            ))
            .header(header::COOKIE, &gh_state_cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(gh_cb.status(), StatusCode::FOUND);
        assert_eq!(gh_cb.headers().get(header::LOCATION).unwrap(), "/");
        let alice_cookie = gh_cb
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .filter_map(|s| s.split(';').next())
            .find(|kv| kv.starts_with("helm_session="))
            .unwrap()
            .to_string();

        // Check /auth/status shows identity + authMethod=sso + authProvider=github
        let alice_status: AuthStatusResponse = client
            .get(format!("{base}/api/v1/auth/status"))
            .header(header::COOKIE, &alice_cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(alice_status.user.as_ref().unwrap().id, alice.id);
        assert_eq!(alice_status.auth_method.as_deref(), Some("sso"));
        assert_eq!(alice_status.auth_provider.as_deref(), Some("github"));

        // Enforce SSO-only: Alice CANNOT re-enable local password login (403)
        assert_eq!(
            client
                .post(format!("{base}/api/v1/auth/password-login/enable"))
                .header(header::ORIGIN, &base)
                .header(header::COOKIE, &alice_cookie)
                .json(&json!({ "newPassword": "ShouldBeBlocked123!" }))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );

        // Last-login-method protection: Alice CANNOT unlink her only GitHub provider (409)
        assert_eq!(
            client
                .post(format!("{base}/api/v1/auth/sso/github/unlink"))
                .header(header::ORIGIN, &base)
                .header(header::COOKIE, &alice_cookie)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );

        // 6. Create local user Bob -> link GitHub to Bob -> disable Bob's local password -> re-enable -> unlink GitHub
        let _bob: UserRecord = client
            .post(format!("{base}/api/v1/auth/users"))
            .header(header::ORIGIN, &base)
            .header(header::COOKIE, &admin_cookie)
            .json(&json!({ "username": "bob", "password": "BobLocalPass123!", "role": "operator" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let bob_login = client
            .post(format!("{base}/api/v1/auth/login"))
            .header(header::ORIGIN, &base)
            .json(&json!({ "username": "bob", "password": "BobLocalPass123!" }))
            .send()
            .await
            .unwrap();
        let bob_cookie = bob_login
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();

        // Bob cannot disable password before linking an SSO provider (409)
        assert_eq!(
            client
                .post(format!("{base}/api/v1/auth/password-login/disable"))
                .header(header::ORIGIN, &base)
                .header(header::COOKIE, &bob_cookie)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );

        // Start interactive link flow for Bob -> GitHub callback links without creating a new user
        let link_start = client
            .post(format!("{base}/api/v1/auth/sso/github/link"))
            .header(header::ORIGIN, &base)
            .header(header::COOKIE, &bob_cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(link_start.status(), StatusCode::OK);
        let link_state_cookie = link_start
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let link_body: serde_json::Value = link_start.json().await.unwrap();
        let link_q: HashMap<String, String> = url::Url::parse(
            link_body["authorizationUrl"].as_str().unwrap(),
        )
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect();
        let link_state = link_q.get("state").unwrap().clone();

        let link_cb = client
            .get(format!(
                "{base}/api/v1/auth/sso/github/callback?code=gh-code-bob&state={link_state}"
            ))
            .header(header::COOKIE, format!("{bob_cookie}; {link_state_cookie}"))
            .send()
            .await
            .unwrap();
        assert_eq!(link_cb.status(), StatusCode::FOUND);
        assert!(link_cb
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap()
            .contains("sso_linked=github"));

        // Now Bob disables local password login -> old password fails, owner local login still works
        assert_eq!(
            client
                .post(format!("{base}/api/v1/auth/password-login/disable"))
                .header(header::ORIGIN, &base)
                .header(header::COOKIE, &bob_cookie)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            client
                .post(format!("{base}/api/v1/auth/login"))
                .header(header::ORIGIN, &base)
                .json(&json!({ "username": "bob", "password": "BobLocalPass123!" }))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        // Owner's local login is unaffected
        assert_eq!(
            client
                .post(format!("{base}/api/v1/auth/login"))
                .header(header::ORIGIN, &base)
                .json(&json!({ "username": "owner", "password": "OwnerPassword123!" }))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );

        // Bob signs back in via GitHub, re-enables local password, then unlinks GitHub cleanly!
        let bob_gh_login = client
            .get(format!("{base}/api/v1/auth/sso/github/login"))
            .send()
            .await
            .unwrap();
        let bob_gh_state = url::Url::parse(
            bob_gh_login
                .headers()
                .get(header::LOCATION)
                .unwrap()
                .to_str()
                .unwrap(),
        )
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "state")
        .unwrap()
        .1
        .into_owned();
        let bob_gh_state_cookie = bob_gh_login
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let bob_gh_cb = client
            .get(format!(
                "{base}/api/v1/auth/sso/github/callback?code=gh-code-bob&state={bob_gh_state}"
            ))
            .header(header::COOKIE, &bob_gh_state_cookie)
            .send()
            .await
            .unwrap();
        let bob_sso_cookie = bob_gh_cb
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .filter_map(|s| s.split(';').next())
            .find(|kv| kv.starts_with("helm_session="))
            .unwrap()
            .to_string();

        assert_eq!(
            client
                .post(format!("{base}/api/v1/auth/password-login/enable"))
                .header(header::ORIGIN, &base)
                .header(header::COOKIE, &bob_sso_cookie)
                .json(&json!({ "newPassword": "BobRestoredPass456!" }))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        // Unlinking GitHub now succeeds because local password is active!
        let after_unlink: UserLoginMethodsView = client
            .post(format!("{base}/api/v1/auth/sso/github/unlink"))
            .header(header::ORIGIN, &base)
            .header(header::COOKIE, &bob_sso_cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(after_unlink.password);
        assert!(after_unlink.providers.is_empty());

        server_task.abort();
        gh_task.abort();
    }

    #[tokio::test]
    async fn rbac_api_key_scopes_verify_and_interactive_openapi_docs() {
        let tmp = TempDir::new().unwrap();
        let db = Database::connect(&tmp.path().join("helm.db")).await.unwrap();
        let (events_tx, _) = broadcast::channel(64);
        let workers = WorkerManager::new(
            db.clone(),
            events_tx.clone(),
            tmp.path().to_path_buf(),
            "0.1.0-test".into(),
        )
        .await
        .unwrap();
        let wake = workers.clone();
        let watchers = FolderWatchManager::new(
            db.clone(),
            events_tx.clone(),
            Arc::new(move || wake.notify_work()),
            workers.clone(),
        );
        let state = AppState {
            runtime: crate::runtime::RuntimeContext::for_tests(tmp.path()),
            db: db.clone(),
            workers,
            watchers,
            events: events_tx,
            data_dir: tmp.path().to_path_buf(),
            web_dir: None,
            started_at: Instant::now(),
            version: "0.1.0-test".into(),
            login_limiter: auth::LoginRateLimiter::default(),
            backups: BackupCoordinator::default(),
            oidc_states: oidc::OidcStateStore::default(),
            auth_runtime: auth::AuthRuntime::default(),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let server_task = tokio::spawn(async move {
            axum::serve(listener, build_router(state)).await.unwrap();
        });
        let client = reqwest::Client::new();

        // Setup admin, operator, viewer, plus read/write/admin API keys
        let setup = client
            .post(format!("{base}/api/v1/auth/setup"))
            .header(header::ORIGIN, &base)
            .json(&json!({ "username": "admin1", "password": "AdminPassword123!" }))
            .send()
            .await
            .unwrap();
        assert_eq!(setup.status(), StatusCode::OK);
        let admin_cookie = setup
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();

        for (uname, role) in [("op1", "operator"), ("view1", "viewer")] {
            assert_eq!(
                client
                    .post(format!("{base}/api/v1/auth/users"))
                    .header(header::ORIGIN, &base)
                    .header(header::COOKIE, &admin_cookie)
                    .json(&json!({ "username": uname, "password": "UserPassword123!", "role": role }))
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::OK
            );
        }
        let login_cookie = |uname: &str| {
            let client = client.clone();
            let base = base.clone();
            let uname = uname.to_string();
            async move {
                let r = client
                    .post(format!("{base}/api/v1/auth/login"))
                    .header(header::ORIGIN, &base)
                    .json(&json!({ "username": uname, "password": "UserPassword123!" }))
                    .send()
                    .await
                    .unwrap();
                assert_eq!(r.status(), StatusCode::OK);
                r.headers()
                    .get(header::SET_COOKIE)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .split(';')
                    .next()
                    .unwrap()
                    .to_string()
            }
        };
        let op_cookie = login_cookie("op1").await;
        let view_cookie = login_cookie("view1").await;

        let mk_key = |name: &str, scope: &str| {
            let client = client.clone();
            let base = base.clone();
            let admin_cookie = admin_cookie.clone();
            let name = name.to_string();
            let scope = scope.to_string();
            async move {
                let r: CreateApiKeyResponse = client
                    .post(format!("{base}/api/v1/auth/api-keys"))
                    .header(header::ORIGIN, &base)
                    .header(header::COOKIE, &admin_cookie)
                    .json(&json!({ "name": name, "scope": scope }))
                    .send()
                    .await
                    .unwrap()
                    .json()
                    .await
                    .unwrap();
                r.api_key
            }
        };
        let read_key = mk_key("Read CI", "read").await;
        let write_key = mk_key("Write CI", "write").await;
        let admin_key = mk_key("Admin CI", "admin").await;

        // 1. Unauthenticated requests blocked on /auth/verify, /openapi.json, /docs, /nodes/tokens
        for path in [
            "/api/v1/auth/verify",
            "/api/v1/openapi.json",
            "/api/v1/docs",
            "/api/v1/nodes/tokens",
        ] {
            assert_eq!(
                client
                    .get(format!("{base}{path}"))
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::UNAUTHORIZED,
                "unauthenticated GET {path} must return 401"
            );
        }

        // 2. /auth/verify works for valid session cookies and API keys
        let v_view: serde_json::Value = client
            .get(format!("{base}/api/v1/auth/verify"))
            .header(header::COOKIE, &view_cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(v_view["valid"], true);
        assert_eq!(v_view["scope"], "read");
        assert_eq!(v_view["user"]["username"], "view1");

        let v_key: serde_json::Value = client
            .get(format!("{base}/api/v1/auth/verify"))
            .header("X-Api-Key", &write_key)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(v_key["valid"], true);
        assert_eq!(v_key["authMethod"], "api_key");
        assert_eq!(v_key["scope"], "write");

        // 3. Interactive API Docs (/docs) & OpenAPI spec (/openapi.json) work with signed-in viewer session
        let spec_resp = client
            .get(format!("{base}/api/v1/openapi.json"))
            .header(header::COOKIE, &view_cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(spec_resp.status(), StatusCode::OK);
        let spec_json: serde_json::Value = spec_resp.json().await.unwrap();
        assert_eq!(spec_json["openapi"], "3.1.0");
        assert!(spec_json["paths"]["/dashboard"]["get"].is_object());
        assert!(spec_json["paths"]["/auth/verify"]["get"].is_object());

        let docs_resp = client
            .get(format!("{base}/api/v1/docs"))
            .header(header::COOKIE, &view_cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(docs_resp.status(), StatusCode::OK);
        let docs_html = docs_resp.text().await.unwrap();
        assert!(docs_html.contains("Helm Interactive API Docs"));
        assert!(docs_html.contains("credentials: 'same-origin'"));

        // 4. Node enrollment tokens are strictly admin-only (blocked for viewer, operator, read key, write key)
        for (label, hdr_name, hdr_val) in [
            ("viewer cookie", header::COOKIE.as_str(), view_cookie.as_str()),
            ("operator cookie", header::COOKIE.as_str(), op_cookie.as_str()),
            ("read key", "X-Api-Key", read_key.as_str()),
            ("write key", "X-Api-Key", write_key.as_str()),
        ] {
            assert_eq!(
                client
                    .get(format!("{base}/api/v1/nodes/tokens"))
                    .header(hdr_name, hdr_val)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::FORBIDDEN,
                "{label} must not list /nodes/tokens"
            );
            assert_eq!(
                client
                    .post(format!("{base}/api/v1/nodes/tokens"))
                    .header(header::ORIGIN, &base)
                    .header(hdr_name, hdr_val)
                    .json(&json!({ "label": "hijack" }))
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::FORBIDDEN,
                "{label} must not create /nodes/tokens"
            );
        }
        assert_eq!(
            client
                .get(format!("{base}/api/v1/nodes/tokens"))
                .header("X-Api-Key", &admin_key)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );

        // 5. Filesystem browsing (/fs/list, /fs/check) blocked for viewer/read key, allowed for operator/write/admin
        let check_dir = tmp.path().to_string_lossy().to_string();
        assert_eq!(
            client
                .get(format!("{base}/api/v1/fs/list"))
                .query(&[("path", &check_dir)])
                .header(header::COOKIE, &view_cookie)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            client
                .get(format!("{base}/api/v1/fs/list"))
                .query(&[("path", &check_dir)])
                .header("X-Api-Key", &read_key)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            client
                .get(format!("{base}/api/v1/fs/list"))
                .query(&[("path", &check_dir)])
                .header(header::COOKIE, &op_cookie)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            client
                .get(format!("{base}/api/v1/fs/check"))
                .query(&[("path", &check_dir)])
                .header("X-Api-Key", &write_key)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );

        // 6. Operator/write key blocked from admin SSO/users/api-keys/backups while viewer self-service works
        for admin_path in [
            "/api/v1/auth/users",
            "/api/v1/auth/api-keys",
            "/api/v1/auth/sso/providers",
            "/api/v1/system/backups",
        ] {
            assert_eq!(
                client
                    .get(format!("{base}{admin_path}"))
                    .header(header::COOKIE, &op_cookie)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::FORBIDDEN,
                "operator must not access {admin_path}"
            );
            assert_eq!(
                client
                    .get(format!("{base}{admin_path}"))
                    .header("X-Api-Key", &write_key)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::FORBIDDEN,
                "write key must not access {admin_path}"
            );
        }
        assert_eq!(
            client
                .get(format!("{base}/api/v1/auth/me/login-methods"))
                .header(header::COOKIE, &view_cookie)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );

        server_task.abort();
    }
}
