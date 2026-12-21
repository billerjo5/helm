mod batch;
mod node_options;
mod config;
mod ctl;
mod ctl_admin;
mod ctl_automation;
mod ctl_dashboards;
mod ctl_recovery;
mod ctl_system;
mod ctl_workers;
mod ctl_access;
mod ctl_config;
mod ctl_mcp;
mod ctl_platform;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};
use helm_core::StorageMode;
use helm_media::{detect_capabilities, set_tool_overrides};
use helm_server::run_server;
use helm_worker::agent::{
    check_node_health, repair_wildcard_connect_url, run_remote_node, RemoteNodeConfig,
};

#[derive(Parser)]
#[command(
    name = "helm",
    version,
    about = "Helm — Open-source media transcoding, health-checking & automation engine"
)]
pub(crate) struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum NodeSubcommand {
    /// Verify that a running node is actively connected to its Helm server (fails when disconnected)
    Healthcheck {
        /// Application home directory (derives default node data directory)
        #[arg(long, env = "HELM_HOME")]
        home: Option<PathBuf>,
        /// Directory for persisted node credentials and health status
        #[arg(long, env = "HELM_NODE_DATA_DIR")]
        data_dir: Option<PathBuf>,
        /// Maximum acceptable heartbeat age in seconds before failing healthcheck
        #[arg(long, default_value_t = 45)]
        max_age_secs: u64,
        /// Output raw JSON
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum Commands {
    /// Stage and verify bilingual episodes from a local JSON manifest
    Batch(batch::BatchArgs),
    /// Start the Helm server (API, Web UI, scanner, scheduler & optional embedded worker)
    Server {
        /// Application home directory (derives config.json, data, logs, cache, and updates paths)
        #[arg(long, env = "HELM_HOME")]
        home: Option<PathBuf>,
        /// Path to persistent JSON configuration file (overridden by env vars and CLI flags)
        #[arg(long, env = "HELM_CONFIG_FILE")]
        config: Option<PathBuf>,
        #[arg(long, env = "HELM_HOST")]
        host: Option<String>,
        #[arg(long, env = "HELM_PORT")]
        port: Option<u16>,
        /// Optional dedicated listener port for the Web UI (separates console traffic from worker API)
        #[arg(long, env = "HELM_UI_PORT")]
        ui_port: Option<u16>,
        /// Optional URL prefix for reverse proxies (e.g. /media/tools)
        #[arg(long, env = "HELM_BASE_PATH")]
        base_path: Option<String>,
        #[arg(long, env = "HELM_DATA_DIR")]
        data_dir: Option<PathBuf>,
        #[arg(long, env = "HELM_LOGS_DIR")]
        logs_dir: Option<PathBuf>,
        #[arg(long, env = "HELM_CACHE_DIR")]
        cache_dir: Option<PathBuf>,
        #[arg(long, env = "HELM_WEB_DIR")]
        web_dir: Option<PathBuf>,
        /// Authentication mode at startup: "required" (enabled) or "open" (disabled)
        #[arg(long, env = "HELM_AUTH_MODE")]
        auth_mode: Option<String>,
        /// Persistent HMAC signing secret for session cookies (min 16 chars; rotating revokes sessions)
        #[arg(long, env = "HELM_AUTH_SECRET", hide_env_values = true)]
        auth_secret: Option<String>,
        /// Initial or recovery administrator username (default: admin)
        #[arg(long, env = "HELM_ADMIN_USERNAME")]
        admin_username: Option<String>,
        /// Seed initial administrator password when zero users exist (never overwrites existing users)
        #[arg(long, env = "HELM_ADMIN_PASSWORD", hide_env_values = true)]
        admin_password: Option<String>,
        /// Recover a forgotten administrator password at startup (pass the new password, or "true" with HELM_ADMIN_PASSWORD)
        #[arg(long, env = "HELM_RESET_ADMIN_PASSWORD", hide_env_values = true)]
        reset_admin_password: Option<String>,
        /// Preconfigure an environment-managed server API key at startup (min 16 chars)
        #[arg(long, env = "HELM_API_KEY", hide_env_values = true)]
        api_key: Option<String>,
        /// Label for the preconfigured startup API key (default: "Startup API Key")
        #[arg(long, env = "HELM_API_KEY_NAME")]
        api_key_name: Option<String>,
        /// Scope for the preconfigured startup API key: read, write, or admin (default: admin)
        #[arg(long, env = "HELM_API_KEY_SCOPE")]
        api_key_scope: Option<String>,
        /// Lock MCP server availability through the environment (true/false; cannot be overridden via UI/API)
        #[arg(long, env = "HELM_MCP_ENABLED")]
        mcp_enabled: Option<String>,
        /// Lock MCP server permissions through the environment (comma-separated: none, read, write, destructive, variables, raw, all)
        #[arg(long, env = "HELM_MCP_PERMISSIONS")]
        mcp_permissions: Option<String>,
        /// Independent MCP authentication token (min 16 chars; accepted only by /api/v1/mcp and GET /api/v1/mcp/settings)
        #[arg(long, env = "HELM_MCP_TOKEN", hide_env_values = true)]
        mcp_token: Option<String>,
        /// Disable the embedded worker node (server-only coordinator mode)
        #[arg(long)]
        no_internal_worker: bool,
        /// Explicitly enable or disable the embedded worker (true/false)
        #[arg(long, env = "HELM_INTERNAL_WORKER")]
        internal_worker: Option<bool>,
        /// Declare container execution mode (disables native binary self-exec upgrades)
        #[arg(long, env = "HELM_IN_CONTAINER", num_args = 0..=1, default_missing_value = "true")]
        in_container: Option<bool>,
        /// Optional container role label (all | server | node)
        #[arg(long, env = "HELM_ROLE")]
        container_role: Option<String>,
        /// Open the Helm console URL in the default browser once on startup
        #[arg(long, env = "HELM_OPEN_BROWSER", num_args = 0..=1, default_missing_value = "true")]
        open_browser: Option<bool>,
        /// Optional release manifest index URL for the updater
        #[arg(long, env = "HELM_UPDATE_INDEX_URL")]
        update_index_url: Option<String>,
        /// Print resolved server configuration as JSON and exit
        #[arg(long)]
        show_config: bool,
        #[command(flatten)]
        tools: config::ToolPathArgs,
    },
    /// Inspect local media tools (FFmpeg, HandBrakeCLI, MKVToolNix, CCExtractor) and GPU encoders
    Doctor {
        #[arg(long)]
        json: bool,
        #[arg(long, env = "HELM_HOME")]
        home: Option<PathBuf>,
        #[arg(long, env = "HELM_CONFIG_FILE")]
        config: Option<PathBuf>,
        #[command(flatten)]
        tools: config::ToolPathArgs,
    },
    /// Start a standalone remote worker node (Linux, macOS, or Windows) or check node health
    Node {
        #[command(subcommand)]
        subcommand: Option<NodeSubcommand>,
        /// Application home directory (derives config.json and default data/cache paths)
        #[arg(long, env = "HELM_HOME")]
        home: Option<PathBuf>,
        /// Path to persistent JSON configuration file (overridden by env vars and CLI flags)
        #[arg(long, env = "HELM_CONFIG_FILE")]
        config: Option<PathBuf>,
        /// Base URL of the Helm server (e.g. http://192.168.1.50:8484 or https://[::1]:8484/media/tools)
        #[arg(long, env = "HELM_SERVER_URL")]
        server: Option<String>,
        /// Alternative to a URL for a plain HTTP connection
        #[arg(long, env = "HELM_SERVER_IP")]
        server_ip: Option<std::net::IpAddr>,
        #[arg(long, env = "HELM_SERVER_PORT")]
        server_port: Option<u16>,
        /// Print launch settings without credentials and exit before connecting
        #[arg(long)]
        show_config: bool,
        /// Append service logs to this file in addition to stderr
        #[arg(long, env = "HELM_NODE_LOG_FILE")]
        log_file: Option<PathBuf>,
        /// Enrollment token (first join) or persistent node token (optional if already enrolled in --data-dir)
        #[arg(long, env = "HELM_NODE_TOKEN", hide_env_values = true)]
        token: Option<String>,
        /// Friendly display name for this worker node (defaults to system hostname)
        #[arg(long, env = "HELM_NODE_NAME")]
        name: Option<String>,
        /// Storage mode: "relay" (zero-mount HTTP streaming) or "direct" (mapped SMB/NFS paths)
        #[arg(long, env = "HELM_STORAGE_MODE")]
        storage_mode: Option<String>,
        /// Directory for persisted node credentials
        #[arg(long, env = "HELM_NODE_DATA_DIR")]
        data_dir: Option<PathBuf>,
        /// Local scratch cache directory for HTTP Relay downloads and encodes
        #[arg(long, env = "HELM_NODE_CACHE_DIR")]
        cache_dir: Option<PathBuf>,
        /// Path to additional private CA PEM certificate bundle for TLS verification
        #[arg(long, env = "HELM_CA_CERT")]
        ca_cert: Option<PathBuf>,
        /// Declare container execution mode
        #[arg(long, env = "HELM_IN_CONTAINER", num_args = 0..=1, default_missing_value = "true")]
        in_container: Option<bool>,
        #[command(flatten)]
        tools: config::ToolPathArgs,
    },
    /// Scriptable management CLI for a running Helm server (status, scan, queue, jobs, backups, updater)
    Ctl(ctl::CtlArgs),
}

// In debug builds clap's generated command tree can exceed the default 2 MiB
// thread stack. Keep parsing and completion generation off the runtime stack.
fn with_cli_stack<T: Send>(build: impl FnOnce() -> T + Send) -> Result<T> {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("helm-cli".into())
            .stack_size(8 * 1024 * 1024)
            .spawn_scoped(scope, build)?
            .join()
            .map_err(|_| anyhow::anyhow!("building the CLI command tree failed"))
    })
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = with_cli_stack(Cli::parse)?;
    let initial_log_file = match &cli.command {
        Commands::Node {
            subcommand: None,
            log_file,
            show_config: false,
            ..
        } => log_file.as_deref(),
        _ => None,
    };
    node_options::logging(initial_log_file)?;

    match cli.command {
        Commands::Batch(args) => batch::run(args).await?,
        Commands::Server {
            home,
            config,
            host,
            port,
            ui_port,
            base_path,
            data_dir,
            logs_dir,
            cache_dir,
            web_dir,
            auth_mode,
            auth_secret,
            admin_username,
            admin_password,
            reset_admin_password,
            api_key,
            api_key_name,
            api_key_scope,
            mcp_enabled,
            mcp_permissions,
            mcp_token,
            no_internal_worker,
            internal_worker,
            in_container,
            container_role,
            open_browser,
            update_index_url,
            show_config,
            tools,
        } => {
            let mut cfg = config::resolve_server_config(config::ServerCliInput {
                home,
                config,
                host,
                port,
                ui_port,
                base_path,
                data_dir,
                logs_dir,
                cache_dir,
                web_dir,
                no_internal_worker,
                internal_worker,
                in_container,
                container_role,
                open_browser,
                update_index_url,
                tools: tools.to_overrides(),
            })?;
            if show_config {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "host": cfg.host,
                        "port": cfg.port,
                        "uiPort": cfg.ui_port,
                        "basePath": cfg.base_path,
                        "homeDir": cfg.home_dir,
                        "configFile": cfg.config_file,
                        "dataDir": cfg.data_dir,
                        "logsDir": cfg.logs_dir,
                        "cacheDir": cfg.cache_dir,
                        "updatesDir": cfg.updates_dir,
                        "webDir": cfg.web_dir,
                        "internalWorker": cfg.internal_worker,
                        "inContainer": cfg.in_container,
                        "containerRole": cfg.container_role,
                        "openBrowser": cfg.open_browser,
                        "updateIndexUrl": cfg.update_index_url,
                        "tools": cfg.tools,
                    }))?
                );
                return Ok(());
            }
            cfg.auth = helm_server::auth::StartupAuthConfig {
                auth_mode, auth_secret, admin_username, admin_password, reset_admin_password,
                api_key, api_key_name, api_key_scope, mcp_enabled, mcp_permissions, mcp_token,
            };
            run_server(cfg).await?;
        }
        Commands::Doctor {
            json,
            home,
            config,
            tools,
        } => {
            let (_, file_cfg) = config::load_config_file(config.as_deref(), home.as_deref())?;
            let merged_tools = tools.to_overrides().merge_over(&file_cfg.tool_overrides());
            set_tool_overrides(merged_tools);
            let caps = detect_capabilities().await;
            if json {
                println!("{}", serde_json::to_string_pretty(&caps)?);
            } else {
                println!("Helm Doctor — Host Media Capabilities");
                println!("  CPU Cores   : {}", caps.cpu_cores);
                println!(
                    "  FFmpeg      : {}{}",
                    caps.ffmpeg_version.as_deref().unwrap_or("NOT FOUND"),
                    caps.tool_paths
                        .get("ffmpeg")
                        .map(|p| format!(" ({p})"))
                        .unwrap_or_default()
                );
                println!(
                    "  FFprobe     : {}{}",
                    caps.ffprobe_version.as_deref().unwrap_or("NOT FOUND"),
                    caps.tool_paths
                        .get("ffprobe")
                        .map(|p| format!(" ({p})"))
                        .unwrap_or_default()
                );
                println!(
                    "  HandBrakeCLI: {}{}",
                    caps.handbrake_version
                        .as_deref()
                        .unwrap_or("not installed (optional)"),
                    caps.tool_paths
                        .get("handbrake")
                        .map(|p| format!(" ({p})"))
                        .unwrap_or_default()
                );
                println!(
                    "  mkvpropedit : {}{}",
                    caps.mkvpropedit_version
                        .as_deref()
                        .unwrap_or("not installed (optional)"),
                    caps.tool_paths
                        .get("mkvpropedit")
                        .map(|p| format!(" ({p})"))
                        .unwrap_or_default()
                );
                println!(
                    "  mkvmerge    : {}{}",
                    caps.mkvmerge_version
                        .as_deref()
                        .unwrap_or("not installed (optional)"),
                    caps.tool_paths
                        .get("mkvmerge")
                        .map(|p| format!(" ({p})"))
                        .unwrap_or_default()
                );
                println!(
                    "  CCExtractor : {}{}",
                    caps.ccextractor_version
                        .as_deref()
                        .unwrap_or("not installed (optional)"),
                    caps.tool_paths
                        .get("ccextractor")
                        .map(|p| format!(" ({p})"))
                        .unwrap_or_default()
                );
                println!(
                    "  GPUs        : {}",
                    if caps.gpus.is_empty() {
                        "none detected".to_string()
                    } else {
                        caps.gpus.join(", ")
                    }
                );
                println!(
                    "  HW Encoders : {}",
                    if caps.hw_encoders.is_empty() {
                        "none verified (CPU fallback active)".to_string()
                    } else {
                        caps.hw_encoders.join(", ")
                    }
                );
            }
        }
        Commands::Node {
            subcommand:
                Some(NodeSubcommand::Healthcheck {
                    home,
                    data_dir,
                    max_age_secs,
                    json,
                }),
            ..
        } => {
            let resolved_dir = data_dir
                .or_else(|| home.map(|h| h.join("data")))
                .unwrap_or_else(|| PathBuf::from("./helm-node-data"));
            let status = check_node_health(&resolved_dir, max_age_secs)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else {
                println!(
                    "OK node={} server={} connected=true updatedAt={}",
                    status.node_name, status.server_url, status.updated_at
                );
            }
        }
        Commands::Node {
            subcommand: None,
            home,
            config,
            server,
            server_ip,
            server_port,
            log_file,
            show_config,
            token,
            name,
            storage_mode,
            data_dir,
            cache_dir,
            ca_cert,
            in_container,
            tools,
        } => {
            let resolved_cfg = config::resolve_node_config(config::NodeCliInput {
                home,
                config,
                server,
                server_ip,
                server_port,
                token,
                name,
                storage_mode,
                data_dir,
                cache_dir,
                log_file,
                ca_cert,
                in_container,
                tools: tools.to_overrides(),
            })?;
            set_tool_overrides(resolved_cfg.tools.clone());

            let raw_server = node_options::endpoint(
                resolved_cfg.server,
                resolved_cfg.server_ip,
                resolved_cfg.server_port,
            )?;
            let (server, repair_warning) =
                repair_wildcard_connect_url(&raw_server, cfg!(windows));
            let mode = StorageMode::from_str_lossy(&resolved_cfg.storage_mode.to_lowercase());
            if show_config {
                let parsed = url::Url::parse(&server)?;
                let address = parsed.origin().ascii_serialization();
                let tls_policy =
                    helm_worker::tls::evaluate_tls_policy(resolved_cfg.ca_cert.as_deref());
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "serverOrigin": address,
                        "serverUrl": server,
                        "connectWarning": repair_warning,
                        "storageMode": mode,
                        "homeDir": resolved_cfg.home_dir,
                        "configFile": resolved_cfg.config_file,
                        "dataDir": resolved_cfg.data_dir,
                        "cacheDir": resolved_cfg.cache_dir,
                        "logFile": resolved_cfg.log_file,
                        "name": resolved_cfg.name,
                        "caCert": resolved_cfg.ca_cert,
                        "inContainer": resolved_cfg.in_container,
                        "tools": resolved_cfg.tools,
                        "tlsPolicy": tls_policy,
                        "initialProvision": helm_worker::controls::provision_from_env()?,
                        "reconnectSecs": helm_worker::controls::reconnect_secs()?,
                    }))?
                );
                return Ok(());
            }
            run_remote_node(RemoteNodeConfig {
                server_url: server,
                token: resolved_cfg.token,
                name: resolved_cfg.name,
                storage_mode: mode,
                data_dir: resolved_cfg.data_dir,
                cache_dir: resolved_cfg.cache_dir,
                version: std::env::var("HELM_VERSION_OVERRIDE")
                    .ok()
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string()),
                ca_cert: resolved_cfg.ca_cert,
                in_container: resolved_cfg.in_container,
            })
            .await?;
        }
        Commands::Ctl(args) => {
            ctl::run_ctl(args).await?;
        }
    }

    Ok(())
}
