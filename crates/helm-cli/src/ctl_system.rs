use anyhow::Result;
use clap::Subcommand;
use reqwest::Method;
use serde_json::{json, Value};

use crate::ctl::{CtlOutput, HelmCtlClient};

#[derive(Subcommand, Debug, Clone)]
pub enum ServerCmd {
    /// Inspect runtime directories, bind ports, base path, and resolved media tool paths
    Runtime,
    /// Check server version, web bundle version mismatch, and node protocol compatibility
    Version,
    /// Inspect server process tree and active child media encoder processes (admin)
    Processes,
    /// Gracefully restart the Helm server and cleanly terminate helper processes (admin)
    Restart {
        /// Optional human-readable reason recorded in server logs
        #[arg(long)]
        reason: Option<String>,
    },
    /// Independently restart the dedicated UI listener when --ui-port is enabled (admin)
    RestartUi,
}

#[derive(Subcommand, Debug, Clone)]
pub enum UpdaterCmd {
    /// Show current updater state, staged version, rollback history, and auto-update policy
    Status,
    /// Check for available releases and release notes without installing
    Check,
    /// List platform release packages and SHA-256 checksums
    Packages {
        /// Target release version (defaults to latest)
        #[arg(long)]
        version: Option<String>,
        /// Target OS filter (defaults to server OS)
        #[arg(long)]
        os: Option<String>,
        /// Target CPU architecture filter (defaults to server arch)
        #[arg(long)]
        arch: Option<String>,
    },
    /// Download, SHA-256 verify, and stage a specific release version
    Install {
        /// Target release version (e.g. 0.2.0)
        version: String,
        /// Optional OS override
        #[arg(long)]
        os: Option<String>,
        /// Optional architecture override
        #[arg(long)]
        arch: Option<String>,
        /// Disallow staging a version older than the currently running server
        #[arg(long)]
        no_downgrade: bool,
    },
    /// Relaunch into a staged release or roll back to the previous release
    Relaunch {
        /// Specific staged or historical version to activate
        #[arg(long)]
        version: Option<String>,
        /// Roll back to the previous recorded release binary
        #[arg(long)]
        rollback: bool,
        /// Skip waiting for active jobs to drain before relaunching
        #[arg(long)]
        no_drain: bool,
        /// Maximum seconds to wait for active jobs to drain
        #[arg(long, default_value_t = 30)]
        drain_timeout: u64,
        /// Do not ask mismatched idle remote nodes to restart
        #[arg(long)]
        no_align_nodes: bool,
        /// Force relaunch even if active jobs remain after drain timeout
        #[arg(long)]
        force: bool,
        /// Preview the release target without changing updater state or restarting
        #[arg(long)]
        dry_run: bool,
    },
    /// Reset stalled updater state and clean up partial downloads
    Reset,
    /// Configure scheduled auto-update window and rollback plan
    Policy {
        #[arg(long)]
        enabled: Option<bool>,
        #[arg(long)]
        channel: Option<String>,
        #[arg(long)]
        window_start: Option<u8>,
        #[arg(long)]
        window_end: Option<u8>,
        #[arg(long)]
        auto_stage: Option<bool>,
        #[arg(long)]
        auto_relaunch: Option<bool>,
        #[arg(long)]
        align_nodes: Option<bool>,
        #[arg(long)]
        keep_previous: Option<u32>,
    },
}

pub async fn execute_server(client: &HelmCtlClient, cmd: ServerCmd) -> Result<CtlOutput> {
    match cmd {
        ServerCmd::Runtime => {
            let res = client
                .request_json(Method::GET, &["api", "v1", "system", "runtime"], &[], None)
                .await?;
            let paths = &res["paths"];
            let lines = vec![
                format!(
                    "Helm v{} ({}/{}, pid {})",
                    res["version"].as_str().unwrap_or("-"),
                    res["os"].as_str().unwrap_or("-"),
                    res["arch"].as_str().unwrap_or("-"),
                    res["pid"]
                ),
                format!(
                    "  Listen       : {}:{} (uiPort: {}, basePath: '{}')",
                    res["host"].as_str().unwrap_or("-"),
                    res["port"],
                    res["uiPort"]
                        .as_u64()
                        .map(|p| p.to_string())
                        .unwrap_or_else(|| "shared".into()),
                    res["basePath"].as_str().unwrap_or("")
                ),
                format!(
                    "  Mode         : internalWorker={}, inContainer={}, tz={}",
                    res["internalWorker"],
                    res["inContainer"],
                    res["timezone"].as_str().unwrap_or("-")
                ),
                format!("  Home Dir     : {}", paths["homeDir"].as_str().unwrap_or("-")),
                format!("  Data Dir     : {}", paths["dataDir"].as_str().unwrap_or("-")),
                format!("  Logs Dir     : {}", paths["logsDir"].as_str().unwrap_or("-")),
                format!("  Updates Dir  : {}", paths["updatesDir"].as_str().unwrap_or("-")),
            ];
            Ok(CtlOutput {
                json: res,
                human: lines.join("\n"),
            })
        }
        ServerCmd::Version => {
            let res = client
                .request_json(Method::GET, &["api", "v1", "system", "version"], &[], None)
                .await?;
            let mismatch = res["versionMismatch"].as_bool().unwrap_or(false);
            let human = format!(
                "Server v{} · Web Bundle {} · Min Node v{}{}",
                res["serverVersion"].as_str().unwrap_or("-"),
                res["webBundleVersion"].as_str().unwrap_or("unconfigured"),
                res["minCompatibleNodeVersion"].as_str().unwrap_or("-"),
                if mismatch { " [MISMATCH]" } else { "" }
            );
            Ok(CtlOutput { json: res, human })
        }
        ServerCmd::Processes => {
            let res = client
                .request_json(Method::GET, &["api", "v1", "system", "processes"], &[], None)
                .await?;
            let srv = &res["server"];
            let mut lines = vec![format!(
                "Server PID {} ({}) · uptime {}s · {} child process(es)",
                srv["pid"],
                srv["name"].as_str().unwrap_or("helm"),
                srv["uptimeSecs"],
                res["children"].as_array().map(|a| a.len()).unwrap_or(0)
            )];
            if let Some(kids) = res["children"].as_array() {
                for k in kids {
                    lines.push(format!(
                        "  PID {} (ppid {})  {}  {}s  {}",
                        k["pid"],
                        k["parentPid"],
                        k["name"].as_str().unwrap_or("-"),
                        k["elapsedSecs"],
                        k["command"].as_str().unwrap_or("")
                    ));
                }
            }
            Ok(CtlOutput {
                json: res,
                human: lines.join("\n"),
            })
        }
        ServerCmd::Restart { reason } => {
            let res = client
                .request_json(
                    Method::POST,
                    &["api", "v1", "system", "restart"],
                    &[],
                    Some(json!({ "reason": reason })),
                )
                .await?;
            let human = format!(
                "Managed server restart initiated (pid {}, terminated {} helper process(es))",
                res["pid"], res["terminatedHelpers"]
            );
            Ok(CtlOutput { json: res, human })
        }
        ServerCmd::RestartUi => {
            let res = client
                .request_json(
                    Method::POST,
                    &["api", "v1", "system", "restart-ui"],
                    &[],
                    None,
                )
                .await?;
            let human = format!(
                "Dedicated UI listener on port {} restarted (count={})",
                res["uiPort"], res["restartCount"]
            );
            Ok(CtlOutput { json: res, human })
        }
    }
}

pub async fn execute_updater(client: &HelmCtlClient, cmd: UpdaterCmd) -> Result<CtlOutput> {
    match cmd {
        UpdaterCmd::Status => {
            let res = client
                .request_json(Method::GET, &["api", "v1", "updater", "status"], &[], None)
                .await?;
            let st = &res["state"];
            let lines = vec![
                format!(
                    "Updater status: {} · active v{} · latest {} · staged {}",
                    st["status"].as_str().unwrap_or("-"),
                    res["serverVersion"].as_str().unwrap_or("-"),
                    st["latestAvailable"].as_str().unwrap_or("unknown"),
                    st["stagedVersion"].as_str().unwrap_or("none")
                ),
                format!(
                    "  Rollback available: {} (previous: {})",
                    res["rollbackAvailable"],
                    st["previousVersion"].as_str().unwrap_or("none")
                ),
            ];
            Ok(CtlOutput {
                json: res,
                human: lines.join("\n"),
            })
        }
        UpdaterCmd::Check => {
            let res = client
                .request_json(Method::POST, &["api", "v1", "updater", "check"], &[], None)
                .await?;
            let mut lines = vec![format!(
                "Current v{} · Latest {} · Update available: {}",
                res["currentVersion"].as_str().unwrap_or("-"),
                res["latestVersion"].as_str().unwrap_or("none"),
                res["updateAvailable"]
            )];
            if let Some(releases) = res["releases"].as_array() {
                for r in releases {
                    lines.push(format!(
                        "  v{}  ({} packages)  {}",
                        r["version"].as_str().unwrap_or("-"),
                        r["packagesCount"],
                        r["publishedAt"].as_str().unwrap_or("-")
                    ));
                }
            }
            Ok(CtlOutput {
                json: res,
                human: lines.join("\n"),
            })
        }
        UpdaterCmd::Packages { version, os, arch } => {
            let res = client
                .request_json(
                    Method::POST,
                    &["api", "v1", "updater", "packages"],
                    &[],
                    Some(json!({ "version": version, "os": os, "arch": arch })),
                )
                .await?;
            let mut lines = vec![format!(
                "Packages for v{} ({}/{}):",
                res["version"].as_str().unwrap_or("-"),
                res["os"].as_str().unwrap_or("-"),
                res["arch"].as_str().unwrap_or("-")
            )];
            if let Some(pkgs) = res["packages"].as_array() {
                for p in pkgs {
                    lines.push(format!(
                        "  {}  {}  sha256={}  {}",
                        p["fileName"].as_str().unwrap_or("-"),
                        p["kind"].as_str().unwrap_or("-"),
                        p["sha256"].as_str().unwrap_or("-"),
                        p["url"].as_str().unwrap_or("-")
                    ));
                }
            }
            Ok(CtlOutput {
                json: res,
                human: lines.join("\n"),
            })
        }
        UpdaterCmd::Install {
            version,
            os,
            arch,
            no_downgrade,
        } => {
            let res = client
                .request_json(
                    Method::POST,
                    &["api", "v1", "updater", "install"],
                    &[],
                    Some(json!({
                        "version": version,
                        "os": os,
                        "arch": arch,
                        "allowDowngrade": !no_downgrade,
                    })),
                )
                .await?;
            let human = format!(
                "Staged v{} ({} bytes, sha256 verified) at {}",
                res["version"].as_str().unwrap_or("-"),
                res["bytesDownloaded"],
                res["binaryPath"].as_str().unwrap_or("-")
            );
            Ok(CtlOutput { json: res, human })
        }
        UpdaterCmd::Relaunch {
            version,
            rollback,
            no_drain,
            drain_timeout,
            no_align_nodes,
            force,
            dry_run,
        } => {
            let res = client
                .request_json(
                    Method::POST,
                    &["api", "v1", "updater", "relaunch"],
                    &[],
                    Some(json!({
                        "version": version,
                        "rollback": rollback,
                        "drainNodes": !no_drain,
                        "drainTimeoutSecs": drain_timeout,
                        "alignNodes": !no_align_nodes,
                        "force": force,
                        "dryRun": dry_run,
                    })),
                )
                .await?;
            let action = if rollback { "Rollback" } else { "Relaunch" };
            let human = format!(
                "{action}: v{} -> v{} (dryRun={}, target={})",
                res["fromVersion"].as_str().unwrap_or("-"),
                res["targetVersion"].as_str().unwrap_or("-"),
                res["dryRun"],
                res["targetBinary"].as_str().unwrap_or("-")
            );
            Ok(CtlOutput { json: res, human })
        }
        UpdaterCmd::Reset => {
            let res = client
                .request_json(Method::POST, &["api", "v1", "updater", "reset"], &[], None)
                .await?;
            let human = format!(
                "Reset updater state from '{}' to '{}' (cleaned {} temp files)",
                res["previousStatus"].as_str().unwrap_or("-"),
                res["status"].as_str().unwrap_or("-"),
                res["cleanedPartFiles"]
            );
            Ok(CtlOutput { json: res, human })
        }
        UpdaterCmd::Policy {
            enabled,
            channel,
            window_start,
            window_end,
            auto_stage,
            auto_relaunch,
            align_nodes,
            keep_previous,
        } => {
            let current = client
                .request_json(Method::GET, &["api", "v1", "updater", "status"], &[], None)
                .await?;
            let mut pol: Value = current["policy"].clone();
            if let Some(v) = enabled {
                pol["enabled"] = json!(v);
            }
            if let Some(v) = channel {
                pol["channel"] = json!(v);
            }
            if let Some(v) = window_start {
                pol["windowStartHour"] = json!(v);
            }
            if let Some(v) = window_end {
                pol["windowEndHour"] = json!(v);
            }
            if let Some(v) = auto_stage {
                pol["autoStage"] = json!(v);
            }
            if let Some(v) = auto_relaunch {
                pol["autoRelaunch"] = json!(v);
            }
            if let Some(v) = align_nodes {
                pol["alignNodesAfterDrain"] = json!(v);
            }
            if let Some(v) = keep_previous {
                pol["rollbackPlan"]["keepPreviousVersions"] = json!(v);
            }
            let res = client
                .request_json(
                    Method::PUT,
                    &["api", "v1", "updater", "policy"],
                    &[],
                    Some(pol),
                )
                .await?;
            let human = format!(
                "Updated auto-update policy: enabled={}, channel={}, window={:02}:00-{:02}:00",
                res["enabled"],
                res["channel"].as_str().unwrap_or("-"),
                res["windowStartHour"].as_u64().unwrap_or(0),
                res["windowEndHour"].as_u64().unwrap_or(0)
            );
            Ok(CtlOutput { json: res, human })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;
    use axum::{Json, Router};
    use helm_core::{ApiKeyScope, CreateApiKeyRequest};
    use helm_db::Database;
    use helm_server::auth::LoginRateLimiter;
    use helm_server::oidc::OidcStateStore;
    use helm_server::runtime::RuntimeContext;
    use helm_server::scanner::FolderWatchManager;
    use helm_server::{build_router, AppState, BackupCoordinator};
    use helm_worker::WorkerManager;
    use sha2::{Digest, Sha256};
    use std::sync::Arc;
    use std::time::Instant;
    use tokio::sync::broadcast;

    #[tokio::test]
    async fn ctl_server_and_updater_commands_enforce_admin_scope_and_run_upgrade_rollback_cycle() {
        let tmp = tempfile::tempdir().unwrap();

        // Mock release catalog server
        let bin_v020 = b"#!/bin/sh\necho v0.2.0\n".to_vec();
        let sha_v020: String = Sha256::digest(&bin_v020)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let mock_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock_addr = mock_listener.local_addr().unwrap();
        let manifest = json!({
            "latest": "0.2.0",
            "releases": [{
                "version": "0.2.0",
                "publishedAt": "2026-12-19T12:00:00Z",
                "prerelease": false,
                "notes": "CLI test release 0.2.0",
                "packages": [{
                    "os": std::env::consts::OS,
                    "arch": std::env::consts::ARCH,
                    "fileName": "helm-0.2.0.bin",
                    "url": format!("http://{mock_addr}/pkg/0.2.0"),
                    "sha256": sha_v020,
                    "sizeBytes": bin_v020.len(),
                    "kind": "binary"
                }]
            }]
        });
        let b2 = bin_v020.clone();
        let mock_app = Router::new()
            .route("/manifest.json", get(move || {
                let m = manifest.clone();
                async move { Json(m) }
            }))
            .route("/pkg/0.2.0", get(move || {
                let b = b2.clone();
                async move { b }
            }));
        let mock_task = tokio::spawn(async move {
            axum::serve(mock_listener, mock_app).await.unwrap();
        });

        // Helm test server with auth enabled
        let db = Database::connect(&tmp.path().join("helm.db")).await.unwrap();
        let pw_hash = helm_server::auth::hash_password("AdminPass12345!".into())
            .await
            .unwrap();
        let admin = db
            .create_user("admin", &pw_hash, helm_core::UserRole::Admin)
            .await
            .unwrap();
        db.set_auth_enabled(true).await.unwrap();
        let admin_key = db
            .create_api_key(
                CreateApiKeyRequest {
                    name: "admin-cli".into(),
                    scope: ApiKeyScope::Admin,
                    expires_in_days: None,
                },
                Some(&admin.id),
            )
            .await
            .unwrap();
        let read_key = db
            .create_api_key(
                CreateApiKeyRequest {
                    name: "read-cli".into(),
                    scope: ApiKeyScope::Read,
                    expires_in_days: None,
                },
                Some(&admin.id),
            )
            .await
            .unwrap();

        let (events_tx, _) = broadcast::channel(16);
        let workers = WorkerManager::new(
            db.clone(),
            events_tx.clone(),
            tmp.path().to_path_buf(),
            "0.1.0".into(),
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
        let (restart_tx, _) = tokio::sync::watch::channel(None);
        let updates_dir = tmp.path().join("updates");
        std::fs::create_dir_all(&updates_dir).unwrap();
        let runtime = Arc::new(RuntimeContext {
            host: "127.0.0.1".into(),
            port: 8484,
            ui_port: Some(8485),
            base_path: String::new(),
            home_dir: tmp.path().to_path_buf(),
            config_file: None,
            data_dir: tmp.path().to_path_buf(),
            logs_dir: tmp.path().join("logs"),
            cache_dir: tmp.path().join("cache"),
            updates_dir,
            internal_worker: true,
            in_container: false,
            container_role: None,
            update_index_url: Some(format!("http://{mock_addr}/manifest.json")),
            tools: helm_core::ToolOverrides::default(),
            updater_lock: tokio::sync::Mutex::new(()),
            restart_tx,
            ui_restart_notify: Arc::new(tokio::sync::Notify::new()),
            ui_restart_count: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        });
        let state = AppState {
            auth_runtime: Default::default(),
            db,
            workers,
            watchers,
            events: events_tx,
            data_dir: tmp.path().to_path_buf(),
            web_dir: None,
            started_at: Instant::now(),
            version: "0.1.0".into(),
            login_limiter: LoginRateLimiter::default(),
            backups: BackupCoordinator::default(),
            oidc_states: OidcStateStore::default(),
            runtime,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let srv_task = tokio::spawn(async move {
            axum::serve(listener, build_router(state)).await.unwrap();
        });

        let read_client = HelmCtlClient::new(&base, Some(read_key.api_key)).unwrap();
        let admin_client = HelmCtlClient::new(&base, Some(admin_key.api_key)).unwrap();

        // Read key cannot run admin-only restart, processes, or updater commands
        assert!(execute_server(&read_client, ServerCmd::Processes).await.is_err());
        assert!(execute_updater(&read_client, UpdaterCmd::Check).await.is_err());

        // Admin key runs full server & updater CLI cycle
        let procs = execute_server(&admin_client, ServerCmd::Processes).await.unwrap();
        assert_eq!(procs.json["server"]["pid"], std::process::id());

        let ui_res = execute_server(&admin_client, ServerCmd::RestartUi).await.unwrap();
        assert_eq!(ui_res.json["restartCount"], 1);

        let chk = execute_updater(&admin_client, UpdaterCmd::Check).await.unwrap();
        assert_eq!(chk.json["latestVersion"], "0.2.0");

        let pkgs = execute_updater(
            &admin_client,
            UpdaterCmd::Packages {
                version: Some("0.2.0".into()),
                os: None,
                arch: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(pkgs.json["packages"][0]["sha256"], sha_v020);

        let inst = execute_updater(
            &admin_client,
            UpdaterCmd::Install {
                version: "0.2.0".into(),
                os: None,
                arch: None,
                no_downgrade: false,
            },
        )
        .await
        .unwrap();
        assert_eq!(inst.json["sha256Verified"], true);

        let relaunch = execute_updater(
            &admin_client,
            UpdaterCmd::Relaunch {
                version: Some("0.2.0".into()),
                rollback: false,
                no_drain: false,
                drain_timeout: 5,
                no_align_nodes: false,
                force: false,
                dry_run: true,
            },
        )
        .await
        .unwrap();
        assert_eq!(relaunch.json["targetVersion"], "0.2.0");

        let rollback = execute_updater(
            &admin_client,
            UpdaterCmd::Relaunch {
                version: None,
                rollback: true,
                no_drain: false,
                drain_timeout: 5,
                no_align_nodes: false,
                force: false,
                dry_run: true,
            },
        )
        .await
        .unwrap();
        assert_eq!(rollback.json["rollback"], true);
        assert_eq!(rollback.json["targetVersion"], "0.1.0");

        let reset = execute_updater(&admin_client, UpdaterCmd::Reset).await.unwrap();
        assert_eq!(reset.json["ok"], true);

        let restart = execute_server(
            &admin_client,
            ServerCmd::Restart {
                reason: Some("cli test".into()),
            },
        )
        .await
        .unwrap();
        assert_eq!(restart.json["restarting"], true);

        srv_task.abort();
        mock_task.abort();
    }
}
