mod batch;
mod ctl;
mod ctl_recovery;
mod ctl_admin;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};
use helm_core::StorageMode;
use helm_media::detect_capabilities;
use helm_server::{run_server, ServerConfig};
use helm_worker::agent::{run_remote_node, RemoteNodeConfig};
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(
    name = "helm",
    version,
    about = "Helm — Open-source media transcoding, health-checking & automation engine"
)]
struct Cli {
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
        server: String,
        /// Enrollment token (first join) or persistent node token (optional if already enrolled in --data-dir)
        #[arg(long, env = "HELM_NODE_TOKEN")]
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
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    match cli.command {
        Commands::Batch(args) => batch::run(args).await?,
        Commands::Server {
            host,
            port,
            data_dir,
            web_dir,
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
            token,
            name,
            storage_mode,
            data_dir,
            cache_dir,
        } => {
            let mode = StorageMode::from_str_lossy(&storage_mode.to_lowercase());
            let resolved_cache = cache_dir.unwrap_or_else(|| data_dir.join("cache"));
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
