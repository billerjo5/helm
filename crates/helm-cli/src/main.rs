mod batch;
mod node_options;
mod ctl;
mod ctl_automation;
mod ctl_dashboards;
mod ctl_recovery;
mod ctl_workers;
mod ctl_access;
mod ctl_admin;
mod ctl_config;
mod ctl_mcp;
mod ctl_platform;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};
use helm_core::StorageMode;
use helm_media::detect_capabilities;
use helm_server::{run_server, ServerConfig};
use helm_worker::agent::{run_remote_node, RemoteNodeConfig};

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
enum Commands {
    /// Stage and verify bilingual episodes from a local JSON manifest, without replacing sources
    Batch(batch::BatchArgs),
    /// Start the Helm server (API, Web UI, scanner, scheduler & embedded worker)
    Server {
        #[arg(long, env = "HELM_HOST", default_value = "0.0.0.0")]
        host: String,
        #[arg(long, env = "HELM_PORT", default_value_t = 8484)]
        port: u16,
        #[arg(long, env = "HELM_DATA_DIR", default_value = "./data")]
        data_dir: PathBuf,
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
    },
    /// Inspect local media tools (FFmpeg, HandBrakeCLI, MKVToolNix) and GPU encoders
    Doctor {
        #[arg(long)]
        json: bool,
    },
    /// Start a standalone remote worker node (Linux or Windows)
    Node {
        /// Base URL of the Helm server (e.g. http://192.168.1.50:8484)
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
        #[arg(long, env = "HELM_STORAGE_MODE", default_value = "relay")]
        storage_mode: String,
        /// Directory for persisted node credentials
        #[arg(long, env = "HELM_NODE_DATA_DIR", default_value = "./helm-node-data")]
        data_dir: PathBuf,
        /// Local scratch cache directory for HTTP Relay downloads and encodes
        #[arg(long, env = "HELM_NODE_CACHE_DIR")]
        cache_dir: Option<PathBuf>,
    },
    /// Scriptable management CLI for a running Helm server (status, scan, queue, jobs, backups)
    Ctl(ctl::CtlArgs),
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    node_options::logging(match &cli.command {
        Commands::Node { log_file, show_config: false, .. } => log_file.as_deref(),
        _ => None,
    })?;
    match cli.command {
        Commands::Batch(args) => batch::run(args).await?,
        Commands::Server {
            host,
            port,
            data_dir,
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
        } => {
            let resolved_web_dir = web_dir.or_else(|| {
                let mut candidates: Vec<PathBuf> = Vec::new();
                if let Ok(exe) = std::env::current_exe() {
                    if let Some(exe_dir) = exe.parent() {
                        candidates.push(exe_dir.join("web"));
                        candidates.push(exe_dir.join("web").join("dist"));
                    }
                }
                candidates.push(PathBuf::from("./web/dist"));
                candidates.push(PathBuf::from("./web"));
                candidates.push(PathBuf::from("/usr/local/share/helm/web"));
                candidates.into_iter().find(|p| p.join("index.html").exists())
            });
            run_server(ServerConfig {
                host,
                port,
                data_dir,
                web_dir: resolved_web_dir,
                auth: helm_server::auth::StartupAuthConfig {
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
                },
            })
            .await?;
        }
        Commands::Doctor { json } => {
            let caps = detect_capabilities().await;
            if json {
                println!("{}", serde_json::to_string_pretty(&caps)?);
            } else {
                println!("Helm Doctor — Host Media Capabilities");
                println!("  CPU Cores   : {}", caps.cpu_cores);
                println!(
                    "  FFmpeg      : {}",
                    caps.ffmpeg_version.as_deref().unwrap_or("NOT FOUND")
                );
                println!(
                    "  FFprobe     : {}",
                    caps.ffprobe_version.as_deref().unwrap_or("NOT FOUND")
                );
                println!(
                    "  HandBrakeCLI: {}",
                    caps.handbrake_version.as_deref().unwrap_or("not installed (optional)")
                );
                println!(
                    "  mkvpropedit : {}",
                    caps.mkvpropedit_version.as_deref().unwrap_or("not installed (optional)")
                );
                println!(
                    "  mkvmerge    : {}",
                    caps.mkvmerge_version.as_deref().unwrap_or("not installed (optional)")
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
        } => {
            let server = node_options::endpoint(server, server_ip, server_port)?;
            let mode = StorageMode::from_str_lossy(&storage_mode.to_lowercase());
            let resolved_cache = cache_dir.unwrap_or_else(|| data_dir.join("cache"));
            if show_config {
                let address = url::Url::parse(&server)?.origin().ascii_serialization();
                println!("{}", serde_json::to_string_pretty(&serde_json::json!({
                    "serverOrigin": address, "storageMode": mode, "dataDir": data_dir,
                    "cacheDir": resolved_cache, "logFile": log_file, "name": name,
                    "initialProvision": helm_worker::controls::provision_from_env()?,
                    "reconnectSecs": helm_worker::controls::reconnect_secs()?,
                }))?);
                return Ok(());
            }
            run_remote_node(RemoteNodeConfig {
                server_url: server,
                token,
                name,
                storage_mode: mode,
                data_dir,
                cache_dir: resolved_cache,
                version: env!("CARGO_PKG_VERSION").to_string(),
            })
            .await?;
        }
        Commands::Ctl(args) => {
            ctl::run_ctl(args).await?;
        }
    }

    Ok(())
}
