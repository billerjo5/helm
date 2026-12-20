use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use futures_util::{SinkExt, StreamExt};
use helm_core::*;
use helm_db::hash_secret_token;
use helm_flow::{execute_flow_with_context, FlowExecutionOutcome, FlowRuntimeContext};
use helm_media::{
    OutputPlan, TrackProcessingPlan, detect_capabilities, is_confirmed_health_corruption,
    is_health_check_cancelled, run_health_check_with_hwaccel, run_transcode,
    select_hwaccel_for_health_decode, probe_file,
};
use reqwest::header::{AUTHORIZATION, CONTENT_LENGTH, CONTENT_RANGE, RANGE};
use serde::{Deserialize, Serialize};
use sysinfo::System;
use tokio::fs::{self, OpenOptions};
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, watch, RwLock};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use crate::bandwidth::{paced_reader, RelayRate};
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::telemetry::query_gpu_metrics;
use crate::{evaluate_local_path_checks, normalize_codec};

const TRANSFER_STALL_TIMEOUT: Duration = Duration::from_secs(60);
const ERROR_BODY_TIMEOUT: Duration = Duration::from_secs(5);
const ERROR_BODY_MAX_BYTES: usize = 2048;
const WS_SEND_TIMEOUT: Duration = Duration::from_secs(10);
const WS_PING_INTERVAL: Duration = Duration::from_secs(15);
const WS_LIVENESS_TIMEOUT: Duration = Duration::from_secs(35);

#[derive(Debug, Clone)]
pub struct RemoteNodeConfig {
    pub server_url: String,
    pub token: Option<String>,
    pub name: Option<String>,
    pub storage_mode: StorageMode,
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub version: String,
    pub ca_cert: Option<PathBuf>,
    pub in_container: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeHealthStatus {
    pub connected: bool,
    pub server_url: String,
    pub node_id: Option<String>,
    pub node_name: String,
    pub version: String,
    pub pid: u32,
    pub updated_at: String,
    pub last_error: Option<String>,
}

pub fn node_health_file_path(data_dir: &Path) -> PathBuf {
    data_dir.join("node-health.json")
}

async fn write_node_health(data_dir: &Path, status: &NodeHealthStatus) {
    let path = node_health_file_path(data_dir);
    let tmp = path.with_extension(format!("json.tmp-{}", Uuid::new_v4().simple()));
    if let Ok(body) = serde_json::to_string_pretty(status) {
        if fs::write(&tmp, body).await.is_ok() {
            let _ = fs::rename(&tmp, &path).await;
        } else {
            let _ = fs::remove_file(&tmp).await;
        }
    }
}

/// Validate that a running remote node is actively connected to its Helm server (`WRK-016`).
pub fn check_node_health(data_dir: &Path, max_age_secs: u64) -> Result<NodeHealthStatus> {
    let path = node_health_file_path(data_dir);
    let raw = std::fs::read_to_string(&path).with_context(|| {
        format!(
            "Node health file not found at {} (node may not be running or has not connected yet)",
            path.display()
        )
    })?;
    let status: NodeHealthStatus =
        serde_json::from_str(&raw).context("Parsing node health status file")?;
    if !status.connected {
        let reason = status
            .last_error
            .as_deref()
            .unwrap_or("disconnected from server");
        return Err(anyhow!(
            "Node '{}' is not connected to {} ({reason})",
            status.node_name,
            status.server_url
        ));
    }
    let updated = chrono::DateTime::parse_from_rfc3339(&status.updated_at)
        .context("Invalid timestamp in node health file")?
        .with_timezone(&chrono::Utc);
    let age_secs = (chrono::Utc::now() - updated).num_seconds().max(0) as u64;
    if age_secs > max_age_secs {
        return Err(anyhow!(
            "Node '{}' heartbeat is stale ({age_secs}s old > {max_age_secs}s limit)",
            status.node_name
        ));
    }
    if status.pid > 0 {
        let mut sys = System::new();
        let target = sysinfo::Pid::from_u32(status.pid);
        sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[target]), true);
        if sys.process(target).is_none() {
            return Err(anyhow!(
                "Node '{}' process (pid {}) is no longer running",
                status.node_name,
                status.pid
            ));
        }
    }
    Ok(status)
}

/// On Windows, connecting to wildcard bind addresses (`0.0.0.0` or `[::]`) fails with
/// `WSAEADDRNOTAVAIL`. Repair them to explicit loopback targets (`127.0.0.1` / `[::1]`) and
/// emit a clear warning message (`WRK-036`).
pub fn repair_wildcard_connect_url(raw: &str, is_windows: bool) -> (String, Option<String>) {
    let trimmed = normalize_server_http_url(raw);
    let Ok(mut parsed) = url::Url::parse(&trimmed) else {
        return (trimmed, None);
    };
    let replacement = match parsed.host_str() {
        Some("0.0.0.0") => Some(("0.0.0.0", "127.0.0.1")),
        Some("[::]") | Some("::") => Some(("[::]", "[::1]")),
        _ => None,
    };
    let Some((orig, target)) = replacement else {
        return (trimmed, None);
    };
    if !is_windows {
        return (
            trimmed,
            Some(format!(
                "Wildcard connect host '{orig}' detected; prefer an explicit loopback or LAN address"
            )),
        );
    }
    if parsed.set_host(Some(target)).is_ok() {
        let repaired = normalize_server_http_url(parsed.as_str());
        (
            repaired,
            Some(format!(
                "Wildcard connect host '{orig}' is not routable on Windows; repaired connect target to '{target}'"
            )),
        )
    } else {
        (trimmed, None)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedCredentials {
    server_url: String,
    node_id: String,
    node_token: String,
    /// SHA-256 hash of the enrollment token originally used to join, so restarting the same
    /// join command reuses saved node credentials while a *different* replacement join token
    /// takes effect cleanly.
    #[serde(default)]
    join_token_hash: Option<String>,
}

fn normalize_server_http_url(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_string()
}

fn derive_ws_url(http_url: &str) -> Result<String> {
    if let Some(rest) = http_url.strip_prefix("https://") {
        Ok(format!("wss://{rest}/api/v1/nodes/ws"))
    } else if let Some(rest) = http_url.strip_prefix("http://") {
        Ok(format!("ws://{rest}/api/v1/nodes/ws"))
    } else if http_url.starts_with("ws://") || http_url.starts_with("wss://") {
        if http_url.ends_with("/api/v1/nodes/ws") {
            Ok(http_url.to_string())
        } else {
            Ok(format!("{http_url}/api/v1/nodes/ws"))
        }
    } else {
        Err(anyhow!(
            "Server URL must start with http:// or https:// (got '{http_url}')"
        ))
    }
}

async fn load_credentials(path: &Path) -> Option<PersistedCredentials> {
    let raw = fs::read_to_string(path).await.ok()?;
    serde_json::from_str(&raw).ok()
}

async fn save_credentials(path: &Path, creds: &PersistedCredentials) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).await?;
    }
    let tmp = path.with_extension(format!("json.tmp-{}", Uuid::new_v4().simple()));
    let body = serde_json::to_string_pretty(creds)?;

    // Create temp file atomically with 0600 mode on Unix BEFORE writing any secret bytes
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        opts.mode(0o600);
    }
    let mut f = opts
        .open(&tmp)
        .await
        .with_context(|| format!("creating temp credential file {}", tmp.display()))?;
    if let Err(e) = f.write_all(body.as_bytes()).await {
        drop(f);
        let _ = fs::remove_file(&tmp).await;
        return Err(e.into());
    }
    if let Err(e) = f.sync_all().await {
        drop(f);
        let _ = fs::remove_file(&tmp).await;
        return Err(e.into());
    }
    drop(f);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600)).await {
            let _ = fs::remove_file(&tmp).await;
            return Err(anyhow!(
                "Failed to enforce 0600 permissions on credential file: {e}"
            ));
        }
    }

    if let Err(e) = fs::rename(&tmp, path).await {
        let _ = fs::remove_file(&tmp).await;
        return Err(e.into());
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedAuth {
    node_id: Option<String>,
    token: String,
    join_token_hash: Option<String>,
    /// True when reusing a legacy credential file (missing `join_token_hash`) while a CLI token
    /// was also supplied: if the server rejects the saved node token, retry once with the CLI
    /// token as a replacement enrollment token.
    fallback_to_cli_on_reject: bool,
    /// When a legacy credential file is accepted by the server alongside a CLI token, backfill
    /// `join_token_hash` on disk so subsequent restarts recognize future replacement tokens.
    backfill_join_hash: Option<String>,
}

/// Decide whether to reuse persisted node credentials or authenticate with a fresh CLI token.
/// - Reuses persisted credentials when `--token` is omitted, matches the saved node token, or
///   matches the original enrollment token that created the persisted credentials.
/// - For legacy credential files written before `join_token_hash` existed, prefers the saved
///   credentials first (so upgrading an existing worker with its original one-use join command
///   keeps working) and falls back to the CLI token if the server rejects the saved credentials.
/// - Switches to the CLI token when the operator supplies a brand-new replacement join token.
fn resolve_auth_credentials(
    persisted: Option<&PersistedCredentials>,
    cli_token: Option<&str>,
    http_base: &str,
    creds_path: &Path,
) -> Result<ResolvedAuth> {
    let trimmed_cli = cli_token.map(str::trim).filter(|s| !s.is_empty());

    if let Some(c) = persisted.filter(|c| c.server_url == http_base) {
        match trimmed_cli {
            None => {
                return Ok(ResolvedAuth {
                    node_id: Some(c.node_id.clone()),
                    token: c.node_token.clone(),
                    join_token_hash: c.join_token_hash.clone(),
                    fallback_to_cli_on_reject: false,
                    backfill_join_hash: None,
                });
            }
            Some(tok) if tok == c.node_token => {
                return Ok(ResolvedAuth {
                    node_id: Some(c.node_id.clone()),
                    token: c.node_token.clone(),
                    join_token_hash: c.join_token_hash.clone(),
                    fallback_to_cli_on_reject: false,
                    backfill_join_hash: None,
                });
            }
            Some(tok) => {
                let cli_hash = hash_secret_token(tok);
                match c.join_token_hash.as_deref() {
                    Some(saved_hash) if saved_hash == cli_hash => {
                        return Ok(ResolvedAuth {
                            node_id: Some(c.node_id.clone()),
                            token: c.node_token.clone(),
                            join_token_hash: c.join_token_hash.clone(),
                            fallback_to_cli_on_reject: false,
                            backfill_join_hash: None,
                        });
                    }
                    None => {
                        // Legacy credential file without `join_token_hash`: try saved credentials
                        // first so existing workers restarted with their original spent one-use
                        // join token stay online, with immediate fallback to the CLI token if the
                        // saved credentials were revoked/deleted.
                        return Ok(ResolvedAuth {
                            node_id: Some(c.node_id.clone()),
                            token: c.node_token.clone(),
                            join_token_hash: None,
                            fallback_to_cli_on_reject: true,
                            backfill_join_hash: Some(cli_hash),
                        });
                    }
                    Some(_) => {
                        // Saved file records a different join_token_hash; treat CLI token as a
                        // brand-new replacement enrollment token below.
                    }
                }
            }
        }
    }

    if let Some(tok) = trimmed_cli {
        return Ok(ResolvedAuth {
            node_id: None,
            token: tok.to_string(),
            join_token_hash: Some(hash_secret_token(tok)),
            fallback_to_cli_on_reject: false,
            backfill_join_hash: None,
        });
    }

    Err(anyhow!(
        "No --token / HELM_NODE_TOKEN provided and no saved credentials found at {}",
        creds_path.display()
    ))
}

/// Run the standalone remote Helm worker node agent with automatic reconnect.
pub async fn run_remote_node(cfg: RemoteNodeConfig) -> Result<()> {
    let (http_base, repair_warning) = repair_wildcard_connect_url(&cfg.server_url, cfg!(windows));
    if let Some(msg) = repair_warning {
        warn!("{msg}");
    }
    let ws_url = derive_ws_url(&http_base)?;
    fs::create_dir_all(&cfg.data_dir).await?;
    fs::create_dir_all(&cfg.cache_dir).await?;

    let creds_path = cfg.data_dir.join("node-credentials.json");
    let hostname = cfg
        .name
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(System::host_name)
        .unwrap_or_else(|| "helm-remote-node".to_string());

    let mut caps = detect_capabilities().await;
    let mut sys = System::new();
    sys.refresh_memory();
    caps.total_memory_bytes = sys.total_memory();
    let shared_caps = Arc::new(RwLock::new(caps.clone()));

    info!(
        name = %hostname,
        server = %http_base,
        storage_mode = ?cfg.storage_mode,
        in_container = cfg.in_container,
        ca_cert = ?cfg.ca_cert,
        hw_encoders = ?caps.hw_encoders,
        gpus = ?caps.gpus,
        "Starting Helm remote worker node"
    );

    let http_client = crate::tls::build_http_client(
        cfg.ca_cert.as_deref(),
        None,
        Some(Duration::from_secs(15)),
        false,
    )?;
    let ws_connector = crate::tls::build_ws_connector(cfg.ca_cert.as_deref())?;

    write_node_health(
        &cfg.data_dir,
        &NodeHealthStatus {
            connected: false,
            server_url: http_base.clone(),
            node_id: None,
            node_name: hostname.clone(),
            version: cfg.version.clone(),
            pid: std::process::id(),
            updated_at: chrono::Utc::now().to_rfc3339(),
            last_error: Some("connecting".to_string()),
        },
    )
    .await;

    let reconnect = crate::controls::reconnect_secs()?;
    let mut backoff_secs = reconnect.unwrap_or(1);
    let mut skip_persisted_once = false;

    loop {
        let persisted = if skip_persisted_once {
            skip_persisted_once = false;
            None
        } else {
            load_credentials(&creds_path).await
        };
        let resolved = resolve_auth_credentials(
            persisted.as_ref(),
            cfg.token.as_deref(),
            &http_base,
            &creds_path,
        )?;
        let fallback_to_cli_on_reject = resolved.fallback_to_cli_on_reject;

        match run_single_ws_session(
            &ws_url,
            &http_base,
            &cfg.data_dir,
            &creds_path,
            &hostname,
            resolved,
            cfg.storage_mode,
            &cfg.cache_dir,
            &cfg.version,
            shared_caps.clone(),
            http_client.clone(),
            ws_connector.clone(),
        )
        .await
        {
            Ok(SessionExit::Stop { restart }) => {
                write_node_health(
                    &cfg.data_dir,
                    &NodeHealthStatus {
                        connected: false,
                        server_url: http_base.clone(),
                        node_id: None,
                        node_name: hostname.clone(),
                        version: cfg.version.clone(),
                        pid: std::process::id(),
                        updated_at: chrono::Utc::now().to_rfc3339(),
                        last_error: Some("stopped by server".to_string()),
                    },
                )
                .await;
                if restart {
                    crate::controls::restart_agent()?;
                }
                return Ok(());
            }
            Ok(SessionExit::AuthRejected(msg)) => {
                write_node_health(
                    &cfg.data_dir,
                    &NodeHealthStatus {
                        connected: false,
                        server_url: http_base.clone(),
                        node_id: None,
                        node_name: hostname.clone(),
                        version: cfg.version.clone(),
                        pid: std::process::id(),
                        updated_at: chrono::Utc::now().to_rfc3339(),
                        last_error: Some(format!("auth rejected: {msg}")),
                    },
                )
                .await;
                if fallback_to_cli_on_reject {
                    warn!(
                        error = %msg,
                        "Saved legacy node credentials were rejected; retrying with supplied --token"
                    );
                    skip_persisted_once = true;
                    continue;
                }
                return Err(anyhow!("Server rejected node authentication: {msg}"));
            }
            Ok(SessionExit::Disconnected { was_welcomed }) => {
                write_node_health(
                    &cfg.data_dir,
                    &NodeHealthStatus {
                        connected: false,
                        server_url: http_base.clone(),
                        node_id: None,
                        node_name: hostname.clone(),
                        version: cfg.version.clone(),
                        pid: std::process::id(),
                        updated_at: chrono::Utc::now().to_rfc3339(),
                        last_error: Some("disconnected from server".to_string()),
                    },
                )
                .await;
                if was_welcomed {
                    backoff_secs = reconnect.unwrap_or(1);
                }
                warn!(
                    retry_in_secs = backoff_secs,
                    "Disconnected from Helm server; reconnecting..."
                );
            }
            Err(err) => {
                write_node_health(
                    &cfg.data_dir,
                    &NodeHealthStatus {
                        connected: false,
                        server_url: http_base.clone(),
                        node_id: None,
                        node_name: hostname.clone(),
                        version: cfg.version.clone(),
                        pid: std::process::id(),
                        updated_at: chrono::Utc::now().to_rfc3339(),
                        last_error: Some(err.to_string()),
                    },
                )
                .await;
                warn!(
                    error = %err,
                    retry_in_secs = backoff_secs,
                    "Connection to Helm server failed; retrying..."
                );
            }
        }

        tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
        backoff_secs = reconnect.unwrap_or((backoff_secs * 2).min(10));
    }
}

enum SessionExit {
    Stop { restart: bool },
    AuthRejected(String),
    Disconnected { was_welcomed: bool },
}

#[allow(clippy::too_many_arguments)]
async fn run_single_ws_session(
    ws_url: &str,
    http_base: &str,
    data_dir: &Path,
    creds_path: &Path,
    node_name: &str,
    auth: ResolvedAuth,
    storage_mode: StorageMode,
    cache_dir: &Path,
    version: &str,
    shared_caps: Arc<RwLock<NodeCapabilities>>,
    http_client: reqwest::Client,
    ws_connector: Option<tokio_tungstenite::Connector>,
) -> Result<SessionExit> {
    let (ws_stream, _) =
        tokio_tungstenite::connect_async_tls_with_config(ws_url, None, false, ws_connector)
            .await
            .with_context(|| format!("connecting to {ws_url}"))?;

    let (mut ws_sink, mut ws_source) = ws_stream.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<NodeToServerMsg>();

    let ResolvedAuth {
        node_id: node_id_opt,
        token: auth_token,
        join_token_hash,
        backfill_join_hash,
        ..
    } = auth;

    // Send Hello handshake immediately
    let hello = NodeToServerMsg::Hello {
        provision: Some(crate::controls::provision_from_env()?),
        node_id: node_id_opt,
        name: node_name.to_string(),
        token: auth_token.clone(),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        version: version.to_string(),
        storage_mode,
        capabilities: shared_caps.read().await.clone(),
    };
    ws_sink
        .send(WsMessage::Text(serde_json::to_string(&hello)?.into()))
        .await?;

    // Wait for Welcome or AuthError before spawning writer/heartbeat tasks
    let http_client = RelayClient {
        http: http_client,
        upload: RelayRate::new(0),
    };
    let (limits_tx, limits_rx) = watch::channel(WorkerLimits::default());
    let mut was_welcomed = false;
    let welcomed_node_id: Option<String>;
    let first_msg = tokio::time::timeout(Duration::from_secs(15), ws_source.next())
        .await
        .map_err(|_| anyhow!("Timed out waiting for server Welcome handshake"))?;

    match first_msg {
        Some(Ok(WsMessage::Text(txt))) => {
            let parsed: ServerToNodeMsg = serde_json::from_str(&txt)?;
            match parsed {
                ServerToNodeMsg::Welcome {
                    node_id,
                    node_token,
                    worker_limits,
                    storage_mode: effective_mode,
                    paused,
                    ..
                } => {
                    http_client.upload.set(worker_limits.relay_upload_mbps);
                    helm_media::process_priority::set_media_priority(worker_limits.media_priority);
                    limits_tx.send_replace(worker_limits.clone());
                    was_welcomed = true;
                    welcomed_node_id = Some(node_id.clone());
                    write_node_health(
                        data_dir,
                        &NodeHealthStatus {
                            connected: true,
                            server_url: http_base.to_string(),
                            node_id: Some(node_id.clone()),
                            node_name: node_name.to_string(),
                            version: version.to_string(),
                            pid: std::process::id(),
                            updated_at: chrono::Utc::now().to_rfc3339(),
                            last_error: None,
                        },
                    )
                    .await;
                    if let Some(tok) = node_token {
                        let creds = PersistedCredentials {
                            server_url: http_base.to_string(),
                            node_id: node_id.clone(),
                            node_token: tok,
                            join_token_hash: join_token_hash.clone(),
                        };
                        if let Err(e) = save_credentials(creds_path, &creds).await {
                            warn!(error = %e, "Failed to persist node credentials");
                        } else {
                            info!(path = %creds_path.display(), "Saved persistent node credentials");
                        }
                    } else if let Some(hash) = backfill_join_hash {
                        let creds = PersistedCredentials {
                            server_url: http_base.to_string(),
                            node_id: node_id.clone(),
                            node_token: auth_token,
                            join_token_hash: Some(hash),
                        };
                        if let Err(e) = save_credentials(creds_path, &creds).await {
                            warn!(error = %e, "Failed to backfill join token hash in node credentials");
                        } else {
                            info!(path = %creds_path.display(), "Upgraded legacy node credentials metadata");
                        }
                    }
                    info!(
                        node_id = %node_id,
                        storage_mode = ?effective_mode,
                        paused,
                        limits = ?worker_limits,
                        "Connected and registered with Helm server"
                    );
                }
                ServerToNodeMsg::AuthError { message } => {
                    return Ok(SessionExit::AuthRejected(message));
                }
                other => {
                    return Err(anyhow!("Unexpected handshake response: {other:?}"));
                }
            }
        }
        Some(Ok(WsMessage::Close(_))) | None => {
            return Ok(SessionExit::Disconnected { was_welcomed });
        }
        Some(Err(e)) => return Err(anyhow!("WebSocket error during handshake: {e}")),
        _ => return Err(anyhow!("Unexpected non-text handshake frame")),
    }

    // Bounded writer loop forwarding outbound messages + periodic Ping probes with a send
    // timeout; any send failure notifies the session supervisor immediately.
    let (ping_tx, mut ping_rx) = mpsc::channel::<()>(4);
    let mut writer_handle = tokio::spawn(async move {
        loop {
            let frame_opt = tokio::select! {
                maybe_msg = out_rx.recv() => {
                    match maybe_msg {
                        Some(msg) => match serde_json::to_string(&msg) {
                            Ok(text) => Some(WsMessage::Text(text.into())),
                            Err(e) => {
                                warn!(error = %e, "Failed to serialize outbound node message");
                                continue;
                            }
                        },
                        None => None,
                    }
                }
                maybe_ping = ping_rx.recv() => {
                    maybe_ping.map(|_| WsMessage::Ping(Vec::new().into()))
                }
            };
            let Some(frame) = frame_opt else {
                break;
            };
            match tokio::time::timeout(WS_SEND_TIMEOUT, ws_sink.send(frame)).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    warn!(error = %e, "WebSocket write failed; terminating session");
                    break;
                }
                Err(_) => {
                    warn!("WebSocket write timed out; terminating session");
                    break;
                }
            }
        }
    });

    let active_cancels: Arc<RwLock<HashMap<String, watch::Sender<bool>>>> =
        Arc::new(RwLock::new(HashMap::new()));

    // Collect GPU telemetry in a decoupled background loop so a slow/hung driver utility
    // can never block heartbeat transmission.
    let cached_gpu: Arc<RwLock<(Option<f32>, Option<u64>, Option<u64>)>> =
        Arc::new(RwLock::new((None, None, None)));
    let gpu_cache_ref = cached_gpu.clone();
    let gpu_task = tokio::spawn(async move {
        loop {
            let sample = query_gpu_metrics().await;
            *gpu_cache_ref.write().await = sample;
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });

    // Heartbeat loop (every 5s) reading only cached GPU metrics
    let hb_tx = out_tx.clone();
    let hb_cancels = active_cancels.clone();
    let hb_gpu = cached_gpu.clone();
    let hb_data_dir = data_dir.to_path_buf();
    let hb_server_url = http_base.to_string();
    let hb_node_id = welcomed_node_id.clone();
    let hb_node_name = node_name.to_string();
    let hb_version = version.to_string();
    let hb_task = tokio::spawn(async move {
        let mut sys = System::new_all();
        let mut peak = 0;
        let mut inhibitor = crate::inhibitor::Inhibitor::default();
        loop {
            sys.refresh_cpu_usage();
            sys.refresh_memory();
            let active_job_ids: Vec<String> = hb_cancels.read().await.keys().cloned().collect();
            let (gpu_usage_pct, gpu_vram_used_mb, gpu_vram_total_mb) = *hb_gpu.read().await;
            let metrics = NodeMetrics {
                cpu_usage_pct: sys.global_cpu_usage(),
                memory_used_bytes: sys.used_memory(),
                memory_total_bytes: sys.total_memory(),
                gpu_usage_pct,
                gpu_vram_used_mb,
                gpu_vram_total_mb,
                active_workers: active_job_ids.len() as u32,
                inhibitor: inhibitor.tick(&limits_rx.borrow(), !active_job_ids.is_empty()),
                ..crate::controls::process_metrics(&mut sys, &mut peak)
            };
            if hb_tx
                .send(NodeToServerMsg::Heartbeat {
                    metrics,
                    active_job_ids,
                })
                .is_err()
            {
                break;
            }
            write_node_health(
                &hb_data_dir,
                &NodeHealthStatus {
                    connected: true,
                    server_url: hb_server_url.clone(),
                    node_id: hb_node_id.clone(),
                    node_name: hb_node_name.clone(),
                    version: hb_version.clone(),
                    pid: std::process::id(),
                    updated_at: chrono::Utc::now().to_rfc3339(),
                    last_error: None,
                },
            )
            .await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });

    // Main supervised session loop: watches reader, writer termination, and Ping/Pong liveness
    let mut last_rx = Instant::now();
    let mut ping_interval = tokio::time::interval(WS_PING_INTERVAL);
    ping_interval.tick().await; // consume immediate first tick
    let mut auth_rejected: Option<String> = None;
    let mut stop = None;

    loop {
        tokio::select! {
            _ = &mut writer_handle => {
                warn!("WebSocket writer exited; reconnecting session");
                break;
            }
            _ = ping_interval.tick() => {
                if last_rx.elapsed() >= WS_LIVENESS_TIMEOUT {
                    warn!("WebSocket liveness timeout (no Pong/traffic from server); reconnecting");
                    break;
                }
                if ping_tx.try_send(()).is_err() {
                    warn!("WebSocket ping queue full; reconnecting");
                    break;
                }
            }
            maybe_frame = ws_source.next() => {
                let Some(frame) = maybe_frame else {
                    break;
                };
                last_rx = Instant::now();
                match frame {
                    Ok(WsMessage::Text(txt)) => {
                        let msg: ServerToNodeMsg = match serde_json::from_str(&txt) {
                            Ok(m) => m,
                            Err(e) => {
                                warn!(error = %e, "Ignoring invalid server message");
                                continue;
                            }
                        };
                        match msg {
                            ServerToNodeMsg::ConfigUpdate {
                                worker_limits,
                                storage_mode,
                                paused,
                                ..
                            } => {
                                http_client.upload.set(worker_limits.relay_upload_mbps);
                                helm_media::process_priority::set_media_priority(worker_limits.media_priority);
                                limits_tx.send_replace(worker_limits.clone());
                                info!(?worker_limits, ?storage_mode, paused, "Applied server config update");
                            }
                            ServerToNodeMsg::StopAgent { restart } => {
                                if active_cancels.read().await.is_empty() {
                                    stop = Some(restart);
                                    break;
                                }
                                warn!("Refused shutdown with an active assignment");
                            }
                            ServerToNodeMsg::AssignJob { assignment } => {
                                let job_id = assignment.job_id.clone();
                                let (cancel_tx, cancel_rx) = watch::channel(false);
                                active_cancels.write().await.insert(job_id.clone(), cancel_tx);

                                let tx_job = out_tx.clone();
                                let cancels_job = active_cancels.clone();
                                let caps_job = shared_caps.read().await.clone();
                                let http_base_job = http_base.to_string();
                                let cache_dir_job = cache_dir.to_path_buf();
                                let client_job = http_client.clone();

                                tokio::spawn(async move {
                                    let res = execute_remote_assignment(
                                        *assignment,
                                        &http_base_job,
                                        &cache_dir_job,
                                        &caps_job,
                                        &client_job,
                                        &tx_job,
                                        cancel_rx,
                                    )
                                    .await;
                                    cancels_job.write().await.remove(&job_id);
                                    let _ = tx_job.send(NodeToServerMsg::JobFinished {
                                        job_id,
                                        result: res,
                                    });
                                });
                            }
                            ServerToNodeMsg::CancelJob { job_id } => {
                                if let Some(tx) = active_cancels.read().await.get(&job_id) {
                                    info!(job_id = %job_id, "Cancelling active remote job");
                                    let _ = tx.send(true);
                                }
                            }
                            ServerToNodeMsg::RedetectCapabilities => {
                                let tx_cap = out_tx.clone();
                                let caps_ref = shared_caps.clone();
                                tokio::spawn(async move {
                                    let mut c = detect_capabilities().await;
                                    let mut sys = System::new();
                                    sys.refresh_memory();
                                    c.total_memory_bytes = sys.total_memory();
                                    *caps_ref.write().await = c.clone();
                                    let _ = tx_cap.send(NodeToServerMsg::CapabilitiesUpdated {
                                        capabilities: c,
                                    });
                                });
                            }
                            ServerToNodeMsg::TestPathMappings {
                                request_id,
                                server_paths,
                                path_mappings,
                            } => {
                                let tx_map = out_tx.clone();
                                tokio::spawn(async move {
                                    let checks =
                                        evaluate_local_path_checks(&server_paths, Some(&path_mappings))
                                            .await;
                                    let _ = tx_map.send(NodeToServerMsg::PathMappingTestResult {
                                        request_id,
                                        checks,
                                    });
                                });
                            }
                            ServerToNodeMsg::AuthError { message } => {
                                auth_rejected = Some(message);
                                break;
                            }
                            ServerToNodeMsg::Welcome { .. } => {}
                        }
                    }
                    Ok(WsMessage::Ping(_)) | Ok(WsMessage::Pong(_)) => {}
                    Ok(WsMessage::Close(_)) => break,
                    Err(e) => {
                        warn!(error = %e, "WebSocket read error");
                        break;
                    }
                    _ => {}
                }
            }
        }
    }

    // Cancel all locally running jobs on ANY session termination so no orphan encodes remain
    for (_, tx) in active_cancels.write().await.drain() {
        let _ = tx.send(true);
    }
    hb_task.abort();
    gpu_task.abort();
    writer_handle.abort();

    if let Some(restart) = stop {
        return Ok(SessionExit::Stop { restart });
    }
    if let Some(message) = auth_rejected {
        return Ok(SessionExit::AuthRejected(message));
    }
    Ok(SessionExit::Disconnected { was_welcomed })
}

async fn execute_remote_assignment(
    assignment: RemoteJobAssignment,
    http_base: &str,
    node_cache_dir: &Path,
    caps: &NodeCapabilities,
    http_client: &RelayClient,
    ws_tx: &mpsc::UnboundedSender<NodeToServerMsg>,
    cancel_rx: watch::Receiver<bool>,
) -> RemoteJobResult {
    let job_id = assignment.job_id.clone();
    let file_id = assignment.file.id.clone();
    let (ptx, mut prx) = mpsc::unbounded_channel::<helm_media::RunProgress>();
    let (ltx, mut lrx) = mpsc::unbounded_channel::<String>();

    let ws_p = ws_tx.clone();
    let jid_p = job_id.clone();
    let fid_p = file_id.clone();
    let prog_task = tokio::spawn(async move {
        let mut last_sent = Instant::now() - Duration::from_secs(5);
        while let Some(p) = prx.recv().await {
            if last_sent.elapsed() >= Duration::from_millis(500) || p.progress_pct >= 100.0 {
                let _ = ws_p.send(NodeToServerMsg::JobProgress {
                    written_bytes: p.written_bytes,
                    job_id: jid_p.clone(),
                    file_id: fid_p.clone(),
                    progress_pct: p.progress_pct,
                    fps: p.fps,
                    speed: p.speed,
                    eta_secs: p.eta_secs,
                    current_step: p.step,
                    command_preview: None,
                });
                last_sent = Instant::now();
            }
        }
    });

    let ws_l = ws_tx.clone();
    let jid_l = job_id.clone();
    let log_task = tokio::spawn(async move {
        let mut batch: Vec<String> = Vec::new();
        let mut last_flush = Instant::now();
        while let Some(line) = lrx.recv().await {
            batch.push(line);
            if batch.len() >= 16 || last_flush.elapsed() >= Duration::from_millis(400) {
                let _ = ws_l.send(NodeToServerMsg::JobLog {
                    job_id: jid_l.clone(),
                    lines: std::mem::take(&mut batch),
                });
                last_flush = Instant::now();
            }
        }
        if !batch.is_empty() {
            let _ = ws_l.send(NodeToServerMsg::JobLog {
                job_id: jid_l,
                lines: batch,
            });
        }
    });

    let result = match run_remote_job_inner(
        &assignment,
        http_base,
        node_cache_dir,
        caps,
        http_client,
        ws_tx,
        ptx,
        ltx.clone(),
        cancel_rx,
    )
    .await
    {
        Ok(res) => res,
        Err(err) => {
            let msg = err.to_string();
            let cancelled = msg.contains("cancelled");
            let _ = ltx.send(format!("[helm:node] Job ended with error: {msg}"));
            RemoteJobResult::Failed {
                error: msg,
                cancelled,
                quality_metrics: None,
                post_webhooks: Vec::new(),
            }
        }
    };

    drop(ltx);
    let _ = prog_task.await;
    let _ = log_task.await;
    result
}

#[allow(clippy::too_many_arguments)]
async fn run_remote_job_inner(
    assignment: &RemoteJobAssignment,
    http_base: &str,
    node_cache_dir: &Path,
    caps: &NodeCapabilities,
    http_client: &RelayClient,
    ws_tx: &mpsc::UnboundedSender<NodeToServerMsg>,
    ptx: mpsc::UnboundedSender<helm_media::RunProgress>,
    ltx: mpsc::UnboundedSender<String>,
    cancel_rx: watch::Receiver<bool>,
) -> Result<RemoteJobResult> {
    let job_id = &assignment.job_id;
    let file = &assignment.file;
    let lib = &assignment.library;

    // Prepare local source & working cache paths based on storage mode.
    // For Relay mode, create `relay_work_dir` BEFORE pulling so ANY error or cancellation during
    // `pull_relay_source` is guaranteed to clean up the directory and partial files.
    let relay_work_dir: Option<PathBuf> = if assignment.storage_mode == StorageMode::Relay {
        let work_dir = node_cache_dir.join(format!("job-{job_id}"));
        fs::create_dir_all(&work_dir).await?;
        Some(work_dir)
    } else {
        None
    };

    let work_fut = async {
        let (local_src, local_cache): (PathBuf, PathBuf) = match assignment.storage_mode {
            StorageMode::Direct => {
                let src = translate_path(&file.abs_path, &assignment.path_mappings).ok_or_else(
                    || anyhow!("No path mapping matched source file '{}'", file.abs_path),
                )?;
                let cache =
                    translate_path(&lib.cache_dir, &assignment.path_mappings).ok_or_else(|| {
                        anyhow!(
                            "No path mapping matched library cache directory '{}'",
                            lib.cache_dir
                        )
                    })?;
                let cache_pb = PathBuf::from(cache);
                fs::create_dir_all(&cache_pb).await?;
                (PathBuf::from(src), cache_pb)
            }
            StorageMode::Relay => {
                let work_dir = relay_work_dir
                    .as_ref()
                    .expect("relay_work_dir initialized for Relay mode")
                    .clone();
                let relay_tok = assignment
                    .relay_token
                    .as_deref()
                    .ok_or_else(|| anyhow!("Missing relay token for Relay storage mode"))?;

                let in_ext = if file.extension.trim().is_empty() {
                    "bin"
                } else {
                    file.extension.trim().trim_start_matches('.')
                };
                let local_input = work_dir.join(format!("source.{in_ext}"));
                let expected_download_size = assignment
                    .transfer_size_bytes
                    .unwrap_or(assignment.source_size_bytes);
                let _ = ltx.send(format!(
                    "[helm:relay] Pulling source {} ({} bytes)...",
                    file.file_name, expected_download_size
                ));
                let _ = ws_tx.send(NodeToServerMsg::JobProgress {
                    written_bytes: None,
                    job_id: job_id.clone(),
                    file_id: file.id.clone(),
                    progress_pct: 0.0,
                    fps: 0.0,
                    speed: 0.0,
                    eta_secs: None,
                    current_step: "Downloading source via HTTP Relay".to_string(),
                    command_preview: None,
                });
                pull_relay_source(
                    &http_client.http,
                    http_base,
                    job_id,
                    relay_tok,
                    expected_download_size,
                    &local_input,
                    &cancel_rx,
                )
                .await?;
                let _ = ltx.send("[helm:relay] Source download complete".to_string());
                (local_input, work_dir)
            }
        };

        execute_local_media_work(
            assignment,
            &local_src,
            &local_cache,
            http_base,
            caps,
            http_client,
            ws_tx,
            ptx,
            ltx,
            cancel_rx,
        )
        .await
    };

    let run_result = work_fut.await;

    // Always clean up the remote node's temporary relay directory (including failed downloads)
    if let Some(work_dir) = relay_work_dir {
        let _ = fs::remove_dir_all(&work_dir).await;
    }

    run_result
}

#[allow(clippy::too_many_arguments)]
async fn execute_local_media_work(
    assignment: &RemoteJobAssignment,
    local_src: &Path,
    local_cache: &Path,
    http_base: &str,
    caps: &NodeCapabilities,
    http_client: &RelayClient,
    ws_tx: &mpsc::UnboundedSender<NodeToServerMsg>,
    ptx: mpsc::UnboundedSender<helm_media::RunProgress>,
    ltx: mpsc::UnboundedSender<String>,
    cancel_rx: watch::Receiver<bool>,
) -> Result<RemoteJobResult> {
    let job_id = &assignment.job_id;
    let file = &assignment.file;
    let lib = &assignment.library;

    if assignment.job_type == JobType::HealthCheck {
        let hwaccel = if assignment.uses_gpu {
            select_hwaccel_for_health_decode(caps)
        } else {
            None
        };
        return match run_health_check_with_hwaccel(
            local_src,
            lib.health_check_mode,
            hwaccel,
            file.duration_secs,
            ptx,
            ltx,
            cancel_rx,
        )
        .await
        {
            Ok(()) => Ok(RemoteJobResult::HealthOk),
            Err(err) => {
                let msg = err.to_string();
                if is_health_check_cancelled(&err) {
                    Ok(RemoteJobResult::Failed {
                        error: msg,
                        cancelled: true,
                        quality_metrics: None,
                        post_webhooks: Vec::new(),
                    })
                } else if is_confirmed_health_corruption(&err) {
                    Ok(RemoteJobResult::HealthCorrupted { error: msg, confirmed: true })
                } else {
                    Ok(RemoteJobResult::Failed {
                        error: msg,
                        cancelled: false,
                        quality_metrics: None,
                        post_webhooks: Vec::new(),
                    })
                }
            }
        };
    }

    // Transcode job — either Flow DAG or quick TranscodeProfile
    if let Some(flow) = &assignment.flow_snapshot {
        let mut local_file = file.clone();
        local_file.abs_path = local_src.to_string_lossy().to_string();
        let mut local_lib = lib.clone();
        local_lib.cache_dir = local_cache.to_string_lossy().to_string();

        let _ = ltx.send(format!(
            "[helm:node] Executing Flow '{}' (v{}) on {}",
            flow.name, flow.version, file.file_name
        ));

        let (
            resume_from_node_id,
            initial_working_file,
            initial_flow_variables,
            initial_quality_metrics,
            initial_error_message,
        ) = if let Some(ref h) = assignment.resume_handoff {
            let init_file = if h.working_is_modified {
                Some((
                    local_src.to_path_buf(),
                    h.working_target_container
                        .clone()
                        .unwrap_or_else(|| file.extension.clone()),
                    true,
                ))
            } else {
                None
            };
            (
                Some(h.resume_node_id.clone()),
                init_file,
                h.flow_variables.clone(),
                h.quality_metrics.clone(),
                h.error_message.clone(),
            )
        } else {
            (None, None, serde_json::Map::new(), None, None)
        };

        let runtime_ctx = FlowRuntimeContext {
            plugins_dir: None,
            plugins: HashMap::new(),
            sub_flows: assignment.sub_flows.clone(),
            global_variables: assignment.global_variables.clone(),
            node_tags: assignment.node_tags.clone(),
            is_embedded: false,
            resume_from_node_id,
            initial_working_file,
            initial_flow_variables,
            initial_quality_metrics,
            initial_error_message,
            allow_in_place_source_edits: false,
            expected_source_identity: None,
        };

        let outcome = execute_flow_with_context(
            job_id,
            &flow.graph,
            &local_file,
            &local_lib,
            assignment.source_size_bytes,
            caps,
            &runtime_ctx,
            ptx,
            ltx.clone(),
            cancel_rx.clone(),
        )
        .await?;

        return match outcome {
            FlowExecutionOutcome::Skip {
                reason,
                quality_metrics,
                post_webhooks,
                ..
            } => Ok(RemoteJobResult::Skipped {
                reason,
                post_webhooks: post_webhooks
                    .into_iter()
                    .map(|w| RemoteWebhook {
                        url: w.url,
                        event_name: w.event_name,
                    })
                    .collect(),
                quality_metrics,
            }),
            FlowExecutionOutcome::Handoff {
                resume_node_id,
                required_tags,
                require_embedded,
                cache_file,
                target_container,
                working_is_modified,
                flow_variables,
                quality_metrics,
                error_message,
                post_webhooks,
                ..
            } => {
                let (cache_file_name, uploaded_to_relay) = if let Some(ref cf) = cache_file {
                    match assignment.storage_mode {
                        StorageMode::Direct => {
                            let fname = cf
                                .file_name()
                                .and_then(|n| n.to_str())
                                .ok_or_else(|| anyhow!("Invalid local handoff cache filename"))?
                                .to_string();
                            (Some(fname), false)
                        }
                        StorageMode::Relay => {
                            let relay_tok = assignment
                                .relay_token
                                .as_deref()
                                .ok_or_else(|| anyhow!("Missing relay token for handoff upload"))?;
                            let _ = ltx.send(
                                "[helm:relay] Uploading mid-flow handoff artifact back to server..."
                                    .to_string(),
                            );
                            push_relay_output(
                                http_client,
                                http_base,
                                job_id,
                                relay_tok,
                                &target_container,
                                cf,
                                &cancel_rx,
                            )
                            .await?;
                            let _ = fs::remove_file(cf).await;
                            (None, true)
                        }
                    }
                } else {
                    (None, false)
                };
                Ok(RemoteJobResult::Handoff {
                    resume_node_id,
                    required_tags,
                    require_embedded,
                    target_container,
                    working_is_modified,
                    cache_file_name,
                    uploaded_to_relay,
                    flow_variables,
                    quality_metrics,
                    error_message,
                    post_webhooks: post_webhooks
                        .into_iter()
                        .map(|w| RemoteWebhook {
                            url: w.url,
                            event_name: w.event_name,
                        })
                        .collect(),
                })
            }
            FlowExecutionOutcome::Fail {
                message,
                quality_metrics,
                post_webhooks,
                ..
            } => {
                let _ = ltx.send(format!("[helm:node] Flow failed: {message}"));
                Ok(RemoteJobResult::Failed {
                    error: message,
                    cancelled: false,
                    quality_metrics,
                    post_webhooks: post_webhooks
                        .into_iter()
                        .map(|w| RemoteWebhook {
                            url: w.url,
                            event_name: w.event_name,
                        })
                        .collect(),
                })
            }
            FlowExecutionOutcome::Stage {
                cache_file,
                target_container,
                size_bytes,
                last_command,
                quality_metrics,
                post_webhooks,
                ..
            } => {
                deliver_transcode_output(
                    assignment,
                    &cache_file,
                    &target_container,
                    size_bytes,
                    true,
                    last_command,
                    quality_metrics,
                    post_webhooks
                        .into_iter()
                        .map(|w| RemoteWebhook {
                            url: w.url,
                            event_name: w.event_name,
                        })
                        .collect(),
                    http_base,
                    http_client,
                    ws_tx,
                    &ltx,
                    &cancel_rx,
                )
                .await
            }
            FlowExecutionOutcome::Replace {
                cache_file,
                target_container,
                size_bytes,
                last_command,
                quality_metrics,
                post_webhooks,
                ..
            } => {
                deliver_transcode_output(
                    assignment,
                    &cache_file,
                    &target_container,
                    size_bytes,
                    false,
                    last_command,
                    quality_metrics,
                    post_webhooks
                        .into_iter()
                        .map(|w| RemoteWebhook {
                            url: w.url,
                            event_name: w.event_name,
                        })
                        .collect(),
                    http_base,
                    http_client,
                    ws_tx,
                    &ltx,
                    &cancel_rx,
                )
                .await
            }
            FlowExecutionOutcome::InPlaceUpdated { .. } => {
                let err = "Direct in-place MKVPropEdit is only supported on the embedded node; switch editMode to 'Working Copy in Cache' for remote nodes".to_string();
                let _ = ltx.send(format!("[helm:node] {err}"));
                Ok(RemoteJobResult::Failed {
                    error: err,
                    cancelled: false,
                    quality_metrics: None,
                    post_webhooks: Vec::new(),
                })
            }
        };
    }

    // Quick transcode profile path
    let profile = &lib.transcode_profile;
    if profile.skip_if_already_target_codec && profile.engine != MediaEngine::Mkvtoolnix {
        let current_codec = file.video_codec.as_deref().unwrap_or("").to_lowercase();
        let target_codec = normalize_codec(&profile.target_codec);
        let current_ext = file.extension.to_lowercase();
        let target_ext = profile.target_container.to_lowercase();
        if normalize_codec(&current_codec) == target_codec && current_ext == target_ext {
            return Ok(RemoteJobResult::Skipped {
                reason: format!("Already {current_codec}/{current_ext}"),
                post_webhooks: vec![],
                quality_metrics: None,
            });
        }
    }

    let ext = profile.target_container.trim().trim_start_matches('.');
    let ext = if ext.is_empty() { "mkv" } else { ext };
    let cache_output = local_cache.join(format!("helm-{job_id}.{ext}"));

    let source_probe = probe_file(local_src).await?;
    let tracks = TrackProcessingPlan::default();
    let plan = OutputPlan::new(&source_probe, profile, &tracks)?;
    let (built, _) = plan.command(local_src, &cache_output, caps)?;
    let _ = ws_tx.send(NodeToServerMsg::JobProgress {
        written_bytes: None,
        job_id: job_id.clone(),
        file_id: file.id.clone(),
        progress_pct: 0.0,
        fps: 0.0,
        speed: 0.0,
        eta_secs: None,
        current_step: "Starting transcode".to_string(),
        command_preview: Some(built.preview.clone()),
    });

    if let Err(err) = run_transcode(
        &built,
        profile.engine,
        file.duration_secs,
        ptx,
        ltx.clone(),
        cancel_rx.clone(),
    )
    .await
    {
        let _ = fs::remove_file(&cache_output).await;
        return Err(err);
    }

    let verified = match plan.verify(&cache_output, assignment.source_size_bytes).await {
        Ok(v) => v,
        Err(err) => {
            let _ = fs::remove_file(&cache_output).await;
            return Err(err);
        }
    };

    deliver_transcode_output(
        assignment,
        &cache_output,
        ext,
        verified.size_bytes,
        lib.staging_mode,
        Some(built.preview),
        None,
        vec![],
        http_base,
        http_client,
        ws_tx,
        &ltx,
        &cancel_rx,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn deliver_transcode_output(
    assignment: &RemoteJobAssignment,
    cache_output: &Path,
    target_container: &str,
    size_bytes: i64,
    want_stage: bool,
    last_command: Option<String>,
    quality_metrics: Option<QualityMetricsSummary>,
    post_webhooks: Vec<RemoteWebhook>,
    http_base: &str,
    http_client: &RelayClient,
    ws_tx: &mpsc::UnboundedSender<NodeToServerMsg>,
    ltx: &mpsc::UnboundedSender<String>,
    cancel_rx: &watch::Receiver<bool>,
) -> Result<RemoteJobResult> {
    match assignment.storage_mode {
        StorageMode::Direct => {
            let fname = cache_output
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| anyhow!("Invalid local cache output filename"))?
                .to_string();
            Ok(RemoteJobResult::TranscodeOutput {
                target_container: target_container.to_string(),
                size_bytes,
                cache_file_name: Some(fname),
                uploaded_to_relay: false,
                want_stage,
                last_command,
                post_webhooks,
                quality_metrics,
            })
        }
        StorageMode::Relay => {
            let relay_tok = assignment
                .relay_token
                .as_deref()
                .ok_or_else(|| anyhow!("Missing relay token for output upload"))?;
            let _ = ltx.send(format!(
                "[helm:relay] Uploading encoded output ({size_bytes} bytes) back to server..."
            ));
            let _ = ws_tx.send(NodeToServerMsg::JobProgress {
                written_bytes: None,
                job_id: assignment.job_id.clone(),
                file_id: assignment.file.id.clone(),
                progress_pct: 99.0,
                fps: 0.0,
                speed: 0.0,
                eta_secs: Some(0.0),
                current_step: "Uploading output via HTTP Relay".to_string(),
                command_preview: last_command.clone(),
            });
            push_relay_output(
                http_client,
                http_base,
                &assignment.job_id,
                relay_tok,
                target_container,
                cache_output,
                cancel_rx,
            )
            .await?;
            let _ = ltx.send("[helm:relay] Output upload complete".to_string());
            Ok(RemoteJobResult::TranscodeOutput {
                target_container: target_container.to_string(),
                size_bytes,
                cache_file_name: None,
                uploaded_to_relay: true,
                want_stage,
                last_command,
                post_webhooks,
                quality_metrics,
            })
        }
    }
}

async fn wait_for_cancel(cancel_rx: &mut watch::Receiver<bool>) {
    loop {
        if *cancel_rx.borrow() {
            return;
        }
        if cancel_rx.changed().await.is_err() {
            // Sender dropped — keep pending so we don't spuriously cancel
            std::future::pending::<()>().await;
        }
    }
}

async fn sleep_or_cancel(dur: Duration, cancel_rx: &mut watch::Receiver<bool>) -> Result<()> {
    tokio::select! {
        _ = wait_for_cancel(cancel_rx) => Err(anyhow!("Job cancelled by user")),
        _ = tokio::time::sleep(dur) => Ok(()),
    }
}

async fn read_bounded_error_body(
    resp: reqwest::Response,
    cancel: &mut watch::Receiver<bool>,
) -> Result<String> {
    let mut stream = resp.bytes_stream();
    let mut buf: Vec<u8> = Vec::new();
    let deadline = tokio::time::Instant::now() + ERROR_BODY_TIMEOUT;

    while buf.len() < ERROR_BODY_MAX_BYTES {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        let next_item = tokio::select! {
            _ = wait_for_cancel(cancel) => return Err(anyhow!("Job cancelled by user")),
            _ = tokio::time::sleep(remaining) => break,
            item = stream.next() => item,
        };
        let Some(Ok(chunk)) = next_item else {
            break;
        };
        let take = (ERROR_BODY_MAX_BYTES - buf.len()).min(chunk.len());
        buf.extend_from_slice(&chunk[..take]);
    }

    Ok(String::from_utf8_lossy(&buf).trim().to_string())
}

/// Parse an HTTP `Content-Range: bytes <start>-<end>/<total>` header.
fn parse_content_range(header_val: &str) -> Option<(u64, u64, u64)> {
    let rest = header_val.trim().strip_prefix("bytes ")?;
    let (range_part, total_part) = rest.split_once('/')?;
    let (start_s, end_s) = range_part.split_once('-')?;
    let start: u64 = start_s.trim().parse().ok()?;
    let end: u64 = end_s.trim().parse().ok()?;
    let total: u64 = total_part.trim().parse().ok()?;
    if start > end || end >= total {
        return None;
    }
    Some((start, end, total))
}

/// Resumable HTTP Range download of the source media file into `dest`, actively watching
/// `cancel_rx`, aborting stalled reads, validating `Content-Range`, and requiring exact length.
async fn pull_relay_source(
    client: &reqwest::Client,
    http_base: &str,
    job_id: &str,
    relay_token: &str,
    expected_size: i64,
    dest: &Path,
    cancel_rx: &watch::Receiver<bool>,
) -> Result<()> {
    let url = format!("{http_base}/api/v1/relay/jobs/{job_id}/source");
    let expected_u64 = u64::try_from(expected_size).ok();
    let mut downloaded: u64 = 0;
    let mut cancel = cancel_rx.clone();

    for attempt in 1..=5u32 {
        if *cancel.borrow() {
            return Err(anyhow!("Job cancelled by user"));
        }

        let mut req = client
            .get(&url)
            .header(AUTHORIZATION, format!("Bearer {relay_token}"));
        if downloaded > 0 {
            req = req.header(RANGE, format!("bytes={downloaded}-"));
        }

        let send_outcome = tokio::select! {
            _ = wait_for_cancel(&mut cancel) => return Err(anyhow!("Job cancelled by user")),
            _ = tokio::time::sleep(TRANSFER_STALL_TIMEOUT) => Err(anyhow!("Relay download request timed out")),
            res = req.send() => res.map_err(|e| anyhow!("{e}")),
        };

        let resp = match send_outcome {
            Ok(r) => r,
            Err(e) if attempt < 5 => {
                warn!(attempt, error = %e, "Relay download request error; retrying");
                sleep_or_cancel(Duration::from_secs(attempt as u64), &mut cancel).await?;
                continue;
            }
            Err(e) => return Err(anyhow!("Relay source download failed: {e}")),
        };

        let status = resp.status();
        if !status.is_success() && status.as_u16() != 206 {
            let body = read_bounded_error_body(resp, &mut cancel).await?;
            return Err(anyhow!("Relay source download returned {status}: {body}"));
        }

        // Validate Content-Range on 206 Partial Content before appending; restart on 200 OK
        let append = if downloaded > 0 && status.as_u16() == 206 {
            let cr_raw = resp
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| anyhow!("Relay 206 response missing Content-Range header"))?;
            let (cr_start, _cr_end, cr_total) = parse_content_range(cr_raw)
                .ok_or_else(|| anyhow!("Relay 206 response had invalid Content-Range '{cr_raw}'"))?;
            if cr_start != downloaded {
                return Err(anyhow!(
                    "Relay Content-Range start mismatch: expected {downloaded}, got {cr_start}"
                ));
            }
            if let Some(exp) = expected_u64.filter(|&n| n > 0) {
                if cr_total != exp {
                    return Err(anyhow!(
                        "Relay Content-Range total mismatch: expected {exp}, got {cr_total}"
                    ));
                }
            }
            true
        } else {
            downloaded = 0;
            false
        };

        let mut file = if append {
            OpenOptions::new().append(true).open(dest).await?
        } else {
            fs::File::create(dest).await?
        };

        let mut stream = resp.bytes_stream();
        let mut stream_err: Option<String> = None;
        loop {
            let next_item = tokio::select! {
                _ = wait_for_cancel(&mut cancel) => return Err(anyhow!("Job cancelled by user")),
                _ = tokio::time::sleep(TRANSFER_STALL_TIMEOUT) => {
                    stream_err = Some("Relay source stream stalled".to_string());
                    break;
                }
                item = stream.next() => item,
            };
            let Some(chunk) = next_item else {
                break;
            };
            match chunk {
                Ok(bytes) => {
                    let next_total = downloaded.saturating_add(bytes.len() as u64);
                    if let Some(exp) = expected_u64.filter(|&n| n > 0) {
                        if next_total > exp {
                            return Err(anyhow!(
                                "Relay source exceeded expected size ({next_total} > {exp} bytes)"
                            ));
                        }
                    }
                    file.write_all(&bytes).await?;
                    downloaded = next_total;
                }
                Err(e) => {
                    stream_err = Some(e.to_string());
                    break;
                }
            }
        }
        file.flush().await?;

        if let Some(e) = stream_err {
            if attempt < 5 {
                warn!(attempt, downloaded, error = %e, "Relay stream interrupted; resuming via Range");
                sleep_or_cancel(Duration::from_secs(attempt as u64), &mut cancel).await?;
                continue;
            }
            return Err(anyhow!("Relay source stream failed after retries: {e}"));
        }

        if let Some(exp) = expected_u64.filter(|&n| n > 0) {
            if downloaded < exp {
                if attempt < 5 {
                    warn!(attempt, downloaded, expected = exp, "Short relay read; resuming via Range");
                    sleep_or_cancel(Duration::from_secs(1), &mut cancel).await?;
                    continue;
                }
                return Err(anyhow!(
                    "Relay source download incomplete after final attempt ({downloaded}/{exp} bytes)"
                ));
            }
        }
        return Ok(());
    }

    error!(job_id, "Exhausted relay source download retries");
    Err(anyhow!("Relay source download incomplete after retries"))
}

#[derive(Clone)]
struct RelayClient {
    http: reqwest::Client,
    upload: RelayRate,
}

/// Stream encoded output file to the server via HTTP PUT without buffering in RAM, actively
/// watching `cancel_rx` and aborting stalled uploads.
async fn push_relay_output(
    client: &RelayClient,
    http_base: &str,
    job_id: &str,
    relay_token: &str,
    ext: &str,
    src: &Path,
    cancel_rx: &watch::Receiver<bool>,
) -> Result<()> {
    let url = format!("{http_base}/api/v1/relay/jobs/{job_id}/output?ext={ext}");
    let total_len = fs::metadata(src).await?.len();
    let mut cancel = cancel_rx.clone();

    for attempt in 1..=3u32 {
        if *cancel.borrow() {
            return Err(anyhow!("Job cancelled by user"));
        }
        let file = fs::File::open(src).await?;
        let started = Instant::now();
        let last_activity_ms = Arc::new(AtomicU64::new(0));
        let activity_ref = last_activity_ms.clone();

        let tracked_stream = paced_reader(file, client.upload.clone()).map(move |chunk| {
            activity_ref.store(started.elapsed().as_millis() as u64, Ordering::Relaxed);
            chunk
        });
        let body = reqwest::Body::wrap_stream(tracked_stream);

        let stall_watch = async {
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                let last_ms = last_activity_ms.load(Ordering::Relaxed);
                let elapsed_ms = started.elapsed().as_millis() as u64;
                if elapsed_ms.saturating_sub(last_ms) >= TRANSFER_STALL_TIMEOUT.as_millis() as u64 {
                    return;
                }
            }
        };

        let send_fut = client.http
            .put(&url)
            .header(AUTHORIZATION, format!("Bearer {relay_token}"))
            .header(CONTENT_LENGTH, total_len)
            .body(body)
            .send();

        let send_res = tokio::select! {
            _ = wait_for_cancel(&mut cancel) => return Err(anyhow!("Job cancelled by user")),
            _ = stall_watch => Err(anyhow!("Relay output upload stalled")),
            res = send_fut => res.map_err(|e| anyhow!("{e}")),
        };

        match send_res {
            Ok(r) if r.status().is_success() => return Ok(()),
            Ok(r) => {
                let st = r.status();
                let txt = read_bounded_error_body(r, &mut cancel).await?;
                if st.is_server_error() && attempt < 3 {
                    warn!(attempt, status = %st, "Relay upload transient error; retrying");
                    sleep_or_cancel(Duration::from_secs(attempt as u64), &mut cancel).await?;
                    continue;
                }
                return Err(anyhow!("Relay output upload failed ({st}): {txt}"));
            }
            Err(e) if attempt < 3 => {
                warn!(attempt, error = %e, "Relay upload error; retrying");
                sleep_or_cancel(Duration::from_secs(attempt as u64), &mut cancel).await?;
            }
            Err(e) => return Err(anyhow!("Relay output upload failed: {e}")),
        }
    }

    Err(anyhow!("Relay output upload failed after retries"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn resolve_auth_credentials_reuses_same_join_token_and_honors_replacement_token() {
        let creds_path = Path::new("/tmp/creds.json");
        let orig_join = "hlm_join_original_token";
        let persisted = PersistedCredentials {
            server_url: "http://127.0.0.1:8484".into(),
            node_id: "node-123".into(),
            node_token: "hlm_node_saved".into(),
            join_token_hash: Some(hash_secret_token(orig_join)),
        };

        // 1. No CLI token -> reuses saved node credentials
        let auth =
            resolve_auth_credentials(Some(&persisted), None, "http://127.0.0.1:8484", creds_path)
                .unwrap();
        assert_eq!(auth.node_id.as_deref(), Some("node-123"));
        assert_eq!(auth.token, "hlm_node_saved");
        assert!(!auth.fallback_to_cli_on_reject);
        assert_eq!(auth.backfill_join_hash, None);

        // 2. Same original join token (e.g. systemd restart) -> reuses saved node credentials
        let auth = resolve_auth_credentials(
            Some(&persisted),
            Some(orig_join),
            "http://127.0.0.1:8484",
            creds_path,
        )
        .unwrap();
        assert_eq!(auth.node_id.as_deref(), Some("node-123"));
        assert_eq!(auth.token, "hlm_node_saved");
        assert!(!auth.fallback_to_cli_on_reject);
        assert_eq!(auth.backfill_join_hash, None);

        // 3. Brand-new replacement join token -> enrolls fresh with new token!
        let new_join = "hlm_join_replacement_token";
        let auth = resolve_auth_credentials(
            Some(&persisted),
            Some(new_join),
            "http://127.0.0.1:8484",
            creds_path,
        )
        .unwrap();
        assert_eq!(auth.node_id, None);
        assert_eq!(auth.token, new_join);
        assert_eq!(auth.join_token_hash, Some(hash_secret_token(new_join)));
        assert!(!auth.fallback_to_cli_on_reject);
        assert_eq!(auth.backfill_join_hash, None);
    }

    #[test]
    fn resolve_auth_credentials_preserves_legacy_credentials_with_cli_fallback() {
        let creds_path = Path::new("/tmp/creds.json");
        let legacy = PersistedCredentials {
            server_url: "http://127.0.0.1:8484".into(),
            node_id: "node-legacy".into(),
            node_token: "hlm_node_legacy_secret".into(),
            join_token_hash: None,
        };
        let cli_join = "hlm_join_spent_original";

        // 1. Legacy file + CLI token -> tries saved node credentials first, with fallback enabled
        let auth = resolve_auth_credentials(
            Some(&legacy),
            Some(cli_join),
            "http://127.0.0.1:8484",
            creds_path,
        )
        .unwrap();
        assert_eq!(auth.node_id.as_deref(), Some("node-legacy"));
        assert_eq!(auth.token, "hlm_node_legacy_secret");
        assert!(auth.fallback_to_cli_on_reject);
        assert_eq!(auth.backfill_join_hash, Some(hash_secret_token(cli_join)));

        // 2. Fallback pass (persisted skipped after AuthRejected) -> enrolls fresh with CLI token
        let fallback = resolve_auth_credentials(
            None,
            Some("hlm_join_fresh_replacement"),
            "http://127.0.0.1:8484",
            creds_path,
        )
        .unwrap();
        assert_eq!(fallback.node_id, None);
        assert_eq!(fallback.token, "hlm_join_fresh_replacement");
        assert!(!fallback.fallback_to_cli_on_reject);
        assert_eq!(
            fallback.join_token_hash,
            Some(hash_secret_token("hlm_join_fresh_replacement"))
        );

        // 3. Legacy file + CLI token equal to saved node token -> reuses without backfilling node token as join hash
        let same_node_tok = resolve_auth_credentials(
            Some(&legacy),
            Some("hlm_node_legacy_secret"),
            "http://127.0.0.1:8484",
            creds_path,
        )
        .unwrap();
        assert_eq!(same_node_tok.node_id.as_deref(), Some("node-legacy"));
        assert!(!same_node_tok.fallback_to_cli_on_reject);
        assert_eq!(same_node_tok.backfill_join_hash, None);
    }

    #[tokio::test]
    async fn legacy_credentials_reconnect_and_backfill_join_token_hash() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let http_base = format!("http://{addr}");
        let ws_url = format!("ws://{addr}/api/v1/nodes/ws");

        let dir = TempDir::new().unwrap();
        let creds_path = dir.path().join("node-credentials.json");
        let spent_join = "hlm_join_one_use_spent";
        let legacy = PersistedCredentials {
            server_url: http_base.clone(),
            node_id: "node-legacy-1".into(),
            node_token: "hlm_node_saved_secret".into(),
            join_token_hash: None,
        };
        save_credentials(&creds_path, &legacy).await.unwrap();

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let msg = ws.next().await.unwrap().unwrap();
            let hello: NodeToServerMsg = serde_json::from_str(msg.to_text().unwrap()).unwrap();
            match hello {
                NodeToServerMsg::Hello { node_id, token, .. } => {
                    assert_eq!(node_id.as_deref(), Some("node-legacy-1"));
                    assert_eq!(token, "hlm_node_saved_secret");
                }
                other => panic!("unexpected msg: {other:?}"),
            }
            let welcome = ServerToNodeMsg::Welcome {
                node_id: "node-legacy-1".into(),
                node_token: None,
                worker_limits: WorkerLimits::default(),
                storage_mode: StorageMode::Relay,
                path_mappings: vec![],
                paused: false,
                lease_secs: 60,
            };
            ws.send(WsMessage::Text(serde_json::to_string(&welcome).unwrap().into()))
                .await
                .unwrap();
            let _ = ws.close(None).await;
        });

        let resolved = resolve_auth_credentials(
            Some(&legacy),
            Some(spent_join),
            &http_base,
            &creds_path,
        )
        .unwrap();
        let exit = run_single_ws_session(
            &ws_url,
            &http_base,
            dir.path(),
            &creds_path,
            "legacy-worker",
            resolved,
            StorageMode::Relay,
            dir.path(),
            "0.3.0-test",
            Arc::new(RwLock::new(NodeCapabilities::default())),
            reqwest::Client::new(),
            None,
        )
        .await
        .unwrap();
        server.await.unwrap();

        assert!(matches!(exit, SessionExit::Disconnected { was_welcomed: true }));
        let upgraded = load_credentials(&creds_path).await.unwrap();
        assert_eq!(upgraded.node_id, "node-legacy-1");
        assert_eq!(upgraded.node_token, "hlm_node_saved_secret");
        assert_eq!(
            upgraded.join_token_hash,
            Some(hash_secret_token(spent_join))
        );
    }

    #[tokio::test]
    async fn legacy_credentials_fallback_to_replacement_cli_token_on_reject() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let http_base = format!("http://{addr}");

        let dir = TempDir::new().unwrap();
        let cache_dir = dir.path().join("cache");
        let creds_path = dir.path().join("node-credentials.json");
        let replacement_join = "hlm_join_fresh_token";
        let legacy = PersistedCredentials {
            server_url: http_base.clone(),
            node_id: "node-deleted".into(),
            node_token: "hlm_node_revoked".into(),
            join_token_hash: None,
        };
        save_credentials(&creds_path, &legacy).await.unwrap();

        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            // Attempt 1: agent sends legacy saved credentials -> server rejects
            let (stream1, _) = listener.accept().await.unwrap();
            let mut ws1 = tokio_tungstenite::accept_async(stream1).await.unwrap();
            let msg1 = ws1.next().await.unwrap().unwrap();
            let hello1: NodeToServerMsg = serde_json::from_str(msg1.to_text().unwrap()).unwrap();
            match hello1 {
                NodeToServerMsg::Hello { node_id, token, .. } => {
                    assert_eq!(node_id.as_deref(), Some("node-deleted"));
                    assert_eq!(token, "hlm_node_revoked");
                }
                other => panic!("unexpected first msg: {other:?}"),
            }
            let auth_err = ServerToNodeMsg::AuthError {
                message: "Unknown or invalid node credentials".into(),
            };
            ws1.send(WsMessage::Text(serde_json::to_string(&auth_err).unwrap().into()))
                .await
                .unwrap();

            // Attempt 2: agent immediately falls back to CLI replacement join token -> server welcomes
            let (stream2, _) = listener.accept().await.unwrap();
            let mut ws2 = tokio_tungstenite::accept_async(stream2).await.unwrap();
            let msg2 = ws2.next().await.unwrap().unwrap();
            let hello2: NodeToServerMsg = serde_json::from_str(msg2.to_text().unwrap()).unwrap();
            match hello2 {
                NodeToServerMsg::Hello { node_id, token, .. } => {
                    assert_eq!(node_id, None);
                    assert_eq!(token, replacement_join);
                }
                other => panic!("unexpected second msg: {other:?}"),
            }
            let welcome = ServerToNodeMsg::Welcome {
                node_id: "node-reenrolled".into(),
                node_token: Some("hlm_node_brand_new".into()),
                worker_limits: WorkerLimits::default(),
                storage_mode: StorageMode::Relay,
                path_mappings: vec![],
                paused: false,
                lease_secs: 60,
            };
            ws2.send(WsMessage::Text(serde_json::to_string(&welcome).unwrap().into()))
                .await
                .unwrap();
            let _ = done_tx.send(());
            // Keep socket open briefly while test inspects credentials
            tokio::time::sleep(Duration::from_secs(5)).await;
        });

        let cfg = RemoteNodeConfig {
            server_url: http_base.clone(),
            token: Some(replacement_join.into()),
            name: Some("fallback-worker".into()),
            storage_mode: StorageMode::Relay,
            data_dir: dir.path().to_path_buf(),
            cache_dir,
            version: "0.3.0-test".into(),
            ca_cert: None,
            in_container: false,
        };
        let agent = tokio::spawn(run_remote_node(cfg));

        tokio::time::timeout(Duration::from_secs(10), done_rx)
            .await
            .expect("agent should fall back to CLI token and enroll")
            .unwrap();

        // Wait briefly for Welcome handler to finish atomic rename of node-credentials.json
        let mut updated = None;
        for _ in 0..40 {
            if let Some(c) = load_credentials(&creds_path).await {
                if c.node_id == "node-reenrolled" {
                    updated = Some(c);
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        agent.abort();
        server.abort();

        let creds = updated.expect("credentials should be overwritten after fallback enrollment");
        assert_eq!(creds.node_token, "hlm_node_brand_new");
        assert_eq!(
            creds.join_token_hash,
            Some(hash_secret_token(replacement_join))
        );
    }

    #[tokio::test]
    async fn save_credentials_writes_atomic_0600_file() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("node-credentials.json");
        let creds = PersistedCredentials {
            server_url: "http://127.0.0.1:8484".into(),
            node_id: "node-1".into(),
            node_token: "hlm_node_secret".into(),
            join_token_hash: Some("abc".into()),
        };
        save_credentials(&path, &creds).await.unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let loaded = load_credentials(&path).await.unwrap();
        assert_eq!(loaded.node_token, "hlm_node_secret");
    }

    #[tokio::test]
    async fn stalled_relay_download_aborts_immediately_on_cancel() {
        // Bind a TCP listener that accepts and holds the socket open without replying
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _hold = tokio::spawn(async move {
            let (_sock, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(30)).await;
        });

        let dir = TempDir::new().unwrap();
        let dest = dir.path().join("in.mkv");
        let client = reqwest::Client::new();
        let (cancel_tx, cancel_rx) = watch::channel(false);

        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            let _ = cancel_tx.send(true);
        });

        let start = Instant::now();
        let res = pull_relay_source(
            &client,
            &format!("http://{addr}"),
            "job-stall",
            "tok",
            1024,
            &dest,
            &cancel_rx,
        )
        .await;
        assert!(res.is_err());
        assert!(res.unwrap_err().to_string().contains("cancelled"));
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn parse_content_range_validates_bounds() {
        assert_eq!(parse_content_range("bytes 100-199/200"), Some((100, 199, 200)));
        assert_eq!(parse_content_range("bytes 0-0/1"), Some((0, 0, 1)));
        assert_eq!(parse_content_range("bytes 200-199/200"), None);
        assert_eq!(parse_content_range("bytes 0-200/200"), None);
        assert_eq!(parse_content_range("items 0-10/20"), None);
    }

    #[tokio::test]
    async fn short_final_download_attempt_returns_error() {
        // Respond with 200 OK and only 5 bytes when expected_size is 100 bytes
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..6 {
                if let Ok((mut sock, _)) = listener.accept().await {
                    let mut buf = [0u8; 1024];
                    let _ = tokio::io::AsyncReadExt::read(&mut sock, &mut buf).await;
                    let resp = "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello";
                    let _ = tokio::io::AsyncWriteExt::write_all(&mut sock, resp.as_bytes()).await;
                }
            }
        });

        let dir = TempDir::new().unwrap();
        let dest = dir.path().join("short.mkv");
        let client = reqwest::Client::new();
        let (_ctx, cancel_rx) = watch::channel(false);

        let res = pull_relay_source(
            &client,
            &format!("http://{addr}"),
            "job-short",
            "tok",
            100,
            &dest,
            &cancel_rx,
        )
        .await;
        server.abort();
        assert!(res.is_err());
        assert!(res.unwrap_err().to_string().contains("incomplete"));
    }

    #[test]
    fn windows_wildcard_connect_host_is_repaired_with_warning() {
        let (repaired_v4, warn_v4) = repair_wildcard_connect_url("http://0.0.0.0:8484/media/tools", true);
        assert_eq!(repaired_v4, "http://127.0.0.1:8484/media/tools");
        assert!(warn_v4.unwrap().contains("127.0.0.1"));

        let (repaired_v6, warn_v6) = repair_wildcard_connect_url("https://[::]:8484", true);
        assert_eq!(repaired_v6, "https://[::1]:8484");
        assert!(warn_v6.unwrap().contains("[::1]"));

        // Non-Windows keeps original host while still emitting guidance
        let (linux_v4, warn_linux) = repair_wildcard_connect_url("http://0.0.0.0:8484", false);
        assert_eq!(linux_v4, "http://0.0.0.0:8484");
        assert!(warn_linux.is_some());

        // Explicit IPv6 literal is preserved and derives clean ws URL
        let (lit_v6, warn_lit) = repair_wildcard_connect_url("http://[::1]:8484/media/tools/", true);
        assert_eq!(lit_v6, "http://[::1]:8484/media/tools");
        assert!(warn_lit.is_none());
        assert_eq!(
            derive_ws_url(&lit_v6).unwrap(),
            "ws://[::1]:8484/media/tools/api/v1/nodes/ws"
        );
    }

    #[tokio::test]
    async fn node_healthcheck_passes_when_connected_and_fails_when_disconnected_or_stale() {
        let dir = TempDir::new().unwrap();
        assert!(check_node_health(dir.path(), 45).is_err());

        write_node_health(
            dir.path(),
            &NodeHealthStatus {
                connected: true,
                server_url: "http://127.0.0.1:8484".into(),
                node_id: Some("node-1".into()),
                node_name: "test-node".into(),
                version: "0.1.0".into(),
                pid: std::process::id(),
                updated_at: chrono::Utc::now().to_rfc3339(),
                last_error: None,
            },
        )
        .await;
        let ok = check_node_health(dir.path(), 45).unwrap();
        assert!(ok.connected);
        assert_eq!(ok.node_id.as_deref(), Some("node-1"));

        write_node_health(
            dir.path(),
            &NodeHealthStatus {
                connected: false,
                server_url: "http://127.0.0.1:8484".into(),
                node_id: Some("node-1".into()),
                node_name: "test-node".into(),
                version: "0.1.0".into(),
                pid: std::process::id(),
                updated_at: chrono::Utc::now().to_rfc3339(),
                last_error: Some("server closed".into()),
            },
        )
        .await;
        assert!(check_node_health(dir.path(), 45).is_err());

        // Stale heartbeat must fail even when connected=true
        write_node_health(
            dir.path(),
            &NodeHealthStatus {
                connected: true,
                server_url: "http://127.0.0.1:8484".into(),
                node_id: Some("node-1".into()),
                node_name: "test-node".into(),
                version: "0.1.0".into(),
                pid: std::process::id(),
                updated_at: (chrono::Utc::now() - chrono::Duration::seconds(120)).to_rfc3339(),
                last_error: None,
            },
        )
        .await;
        assert!(check_node_health(dir.path(), 45).is_err());

        // Non-existent PID must fail even with a fresh heartbeat
        write_node_health(
            dir.path(),
            &NodeHealthStatus {
                connected: true,
                server_url: "http://127.0.0.1:8484".into(),
                node_id: Some("node-1".into()),
                node_name: "test-node".into(),
                version: "0.1.0".into(),
                pid: u32::MAX - 1,
                updated_at: chrono::Utc::now().to_rfc3339(),
                last_error: None,
            },
        )
        .await;
        assert!(check_node_health(dir.path(), 45).is_err());
    }
}
