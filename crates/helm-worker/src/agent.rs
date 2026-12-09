use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use futures_util::{SinkExt, StreamExt};
use helm_core::*;
use helm_flow::{execute_flow, FlowExecutionOutcome};
use helm_media::{
    build_transcode_command, detect_capabilities, run_health_check, run_transcode,
    verify_output_file,
};
use reqwest::header::{AUTHORIZATION, CONTENT_LENGTH, RANGE};
use serde::{Deserialize, Serialize};
use sysinfo::System;
use tokio::fs::{self, OpenOptions};
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, watch, RwLock};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_util::io::ReaderStream;
use tracing::{error, info, warn};

use crate::telemetry::query_gpu_metrics;
use crate::{evaluate_local_path_checks, normalize_codec};

#[derive(Debug, Clone)]
pub struct RemoteNodeConfig {
    pub server_url: String,
    pub token: Option<String>,
    pub name: Option<String>,
    pub storage_mode: StorageMode,
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedCredentials {
    server_url: String,
    node_id: String,
    node_token: String,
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
    let tmp = path.with_extension("json.tmp");
    let body = serde_json::to_string_pretty(creds)?;
    fs::write(&tmp, body).await?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp, path).await?;
    Ok(())
}

/// Run the standalone remote Helm worker node agent with automatic reconnect.
pub async fn run_remote_node(cfg: RemoteNodeConfig) -> Result<()> {
    let http_base = normalize_server_http_url(&cfg.server_url);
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
        hw_encoders = ?caps.hw_encoders,
        gpus = ?caps.gpus,
        "Starting Helm remote worker node"
    );

    let http_client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .build()?;

    let mut backoff_secs = 1u64;

    loop {
        let persisted = load_credentials(&creds_path).await;
        // Prefer persisted node credential for the same server unless the user explicitly passed
        // a brand-new non-matching token on the CLI.
        let (node_id_opt, auth_token) = match (&persisted, &cfg.token) {
            (Some(c), _) if c.server_url == http_base => {
                (Some(c.node_id.clone()), c.node_token.clone())
            }
            (_, Some(tok)) if !tok.trim().is_empty() => (None, tok.trim().to_string()),
            _ => {
                return Err(anyhow!(
                    "No --token / HELM_NODE_TOKEN provided and no saved credentials found at {}",
                    creds_path.display()
                ));
            }
        };

        match run_single_ws_session(
            &ws_url,
            &http_base,
            &creds_path,
            &hostname,
            node_id_opt,
            auth_token,
            cfg.storage_mode,
            &cfg.cache_dir,
            &cfg.version,
            shared_caps.clone(),
            http_client.clone(),
        )
        .await
        {
            Ok(SessionExit::AuthRejected(msg)) => {
                return Err(anyhow!("Server rejected node authentication: {msg}"));
            }
            Ok(SessionExit::Disconnected { was_welcomed }) => {
                if was_welcomed {
                    backoff_secs = 1;
                }
                warn!(
                    retry_in_secs = backoff_secs,
                    "Disconnected from Helm server; reconnecting..."
                );
            }
            Err(err) => {
                warn!(
                    error = %err,
                    retry_in_secs = backoff_secs,
                    "Connection to Helm server failed; retrying..."
                );
            }
        }

        tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
        backoff_secs = (backoff_secs * 2).min(10);
    }
}

enum SessionExit {
    AuthRejected(String),
    Disconnected { was_welcomed: bool },
}

#[allow(clippy::too_many_arguments)]
async fn run_single_ws_session(
    ws_url: &str,
    http_base: &str,
    creds_path: &Path,
    node_name: &str,
    node_id_opt: Option<String>,
    auth_token: String,
    storage_mode: StorageMode,
    cache_dir: &Path,
    version: &str,
    shared_caps: Arc<RwLock<NodeCapabilities>>,
    http_client: reqwest::Client,
) -> Result<SessionExit> {
    let (ws_stream, _) = tokio_tungstenite::connect_async(ws_url)
        .await
        .with_context(|| format!("connecting to {ws_url}"))?;

    let (mut ws_sink, mut ws_source) = ws_stream.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<NodeToServerMsg>();

    // Send Hello handshake immediately
    let hello = NodeToServerMsg::Hello {
        node_id: node_id_opt,
        name: node_name.to_string(),
        token: auth_token,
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
    let mut was_welcomed = false;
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
                    was_welcomed = true;
                    if let Some(tok) = node_token {
                        let creds = PersistedCredentials {
                            server_url: http_base.to_string(),
                            node_id: node_id.clone(),
                            node_token: tok,
                        };
                        if let Err(e) = save_credentials(creds_path, &creds).await {
                            warn!(error = %e, "Failed to persist node credentials");
                        } else {
                            info!(path = %creds_path.display(), "Saved persistent node credentials");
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

    // Writer loop forwarding outbound messages to WebSocket sink
    let writer_task = tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            match serde_json::to_string(&msg) {
                Ok(text) => {
                    if ws_sink.send(WsMessage::Text(text.into())).await.is_err() {
                        break;
                    }
                }
                Err(e) => warn!(error = %e, "Failed to serialize outbound node message"),
            }
        }
    });

    let active_cancels: Arc<RwLock<HashMap<String, watch::Sender<bool>>>> =
        Arc::new(RwLock::new(HashMap::new()));

    // Heartbeat & telemetry loop (every 5s)
    let hb_tx = out_tx.clone();
    let hb_cancels = active_cancels.clone();
    let hb_task = tokio::spawn(async move {
        let mut sys = System::new_all();
        loop {
            sys.refresh_cpu_usage();
            sys.refresh_memory();
            let active_job_ids: Vec<String> = hb_cancels.read().await.keys().cloned().collect();
            let (gpu_usage_pct, gpu_vram_used_mb, gpu_vram_total_mb) = query_gpu_metrics().await;
            let metrics = NodeMetrics {
                cpu_usage_pct: sys.global_cpu_usage(),
                memory_used_bytes: sys.used_memory(),
                memory_total_bytes: sys.total_memory(),
                gpu_usage_pct,
                gpu_vram_used_mb,
                gpu_vram_total_mb,
                active_workers: active_job_ids.len() as u32,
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
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });

    // Main inbound command loop
    while let Some(frame) = ws_source.next().await {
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
                        info!(?worker_limits, ?storage_mode, paused, "Applied server config update");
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
                        hb_task.abort();
                        writer_task.abort();
                        return Ok(SessionExit::AuthRejected(message));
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

    // Cancel any locally running jobs on disconnect so we don't leak orphan ffmpeg processes
    for (_, tx) in active_cancels.write().await.drain() {
        let _ = tx.send(true);
    }
    hb_task.abort();
    writer_task.abort();

    Ok(SessionExit::Disconnected { was_welcomed })
}

async fn execute_remote_assignment(
    assignment: RemoteJobAssignment,
    http_base: &str,
    node_cache_dir: &Path,
    caps: &NodeCapabilities,
    http_client: &reqwest::Client,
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
    http_client: &reqwest::Client,
    ws_tx: &mpsc::UnboundedSender<NodeToServerMsg>,
    ptx: mpsc::UnboundedSender<helm_media::RunProgress>,
    ltx: mpsc::UnboundedSender<String>,
    cancel_rx: watch::Receiver<bool>,
) -> Result<RemoteJobResult> {
    let job_id = &assignment.job_id;
    let file = &assignment.file;
    let lib = &assignment.library;

    // Prepare local source & working cache paths based on storage mode
    let mut relay_work_dir: Option<PathBuf> = None;
    let (local_src, local_cache): (PathBuf, PathBuf) = match assignment.storage_mode {
        StorageMode::Direct => {
            let src = translate_path(&file.abs_path, &assignment.path_mappings).ok_or_else(|| {
                anyhow!(
                    "No path mapping matched source file '{}'",
                    file.abs_path
                )
            })?;
            let cache = translate_path(&lib.cache_dir, &assignment.path_mappings).ok_or_else(|| {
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
            let relay_tok = assignment
                .relay_token
                .as_deref()
                .ok_or_else(|| anyhow!("Missing relay token for Relay storage mode"))?;
            let work_dir = node_cache_dir.join(format!("job-{job_id}"));
            fs::create_dir_all(&work_dir).await?;
            relay_work_dir = Some(work_dir.clone());

            let in_ext = if file.extension.trim().is_empty() {
                "bin"
            } else {
                file.extension.trim().trim_start_matches('.')
            };
            let local_input = work_dir.join(format!("source.{in_ext}"));
            let _ = ltx.send(format!(
                "[helm:relay] Pulling source {} ({} bytes)...",
                file.file_name, assignment.source_size_bytes
            ));
            let _ = ws_tx.send(NodeToServerMsg::JobProgress {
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
                http_client,
                http_base,
                job_id,
                relay_tok,
                assignment.source_size_bytes,
                &local_input,
                &cancel_rx,
            )
            .await?;
            let _ = ltx.send("[helm:relay] Source download complete".to_string());
            (local_input, work_dir)
        }
    };

    let run_result = execute_local_media_work(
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
    .await;

    // Always clean up the remote node's temporary relay directory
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
    http_client: &reqwest::Client,
    ws_tx: &mpsc::UnboundedSender<NodeToServerMsg>,
    ptx: mpsc::UnboundedSender<helm_media::RunProgress>,
    ltx: mpsc::UnboundedSender<String>,
    cancel_rx: watch::Receiver<bool>,
) -> Result<RemoteJobResult> {
    let job_id = &assignment.job_id;
    let file = &assignment.file;
    let lib = &assignment.library;

    if assignment.job_type == JobType::HealthCheck {
        return match run_health_check(
            local_src,
            lib.health_check_mode,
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
                if msg.contains("cancelled") {
                    Ok(RemoteJobResult::Failed {
                        error: msg,
                        cancelled: true,
                    })
                } else {
                    Ok(RemoteJobResult::HealthCorrupted { error: msg })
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

        let outcome = execute_flow(
            job_id,
            &flow.graph,
            &local_file,
            &local_lib,
            assignment.source_size_bytes,
            caps,
            ptx,
            ltx.clone(),
            cancel_rx.clone(),
        )
        .await?;

        return match outcome {
            FlowExecutionOutcome::Skip {
                reason,
                post_webhooks,
            } => Ok(RemoteJobResult::Skipped {
                reason,
                post_webhooks: post_webhooks
                    .into_iter()
                    .map(|w| RemoteWebhook {
                        url: w.url,
                        event_name: w.event_name,
                    })
                    .collect(),
            }),
            FlowExecutionOutcome::Fail { message } => Err(anyhow!(message)),
            FlowExecutionOutcome::Stage {
                cache_file,
                target_container,
                size_bytes,
                last_command,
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
            });
        }
    }

    let ext = profile.target_container.trim().trim_start_matches('.');
    let ext = if ext.is_empty() { "mkv" } else { ext };
    let cache_output = local_cache.join(format!("helm-{job_id}.{ext}"));

    let built = build_transcode_command(local_src, &cache_output, profile, caps)?;
    let _ = ws_tx.send(NodeToServerMsg::JobProgress {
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

    let verified = match verify_output_file(
        &cache_output,
        assignment.source_size_bytes,
        file.duration_secs,
        profile,
    )
    .await
    {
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
    post_webhooks: Vec<RemoteWebhook>,
    http_base: &str,
    http_client: &reqwest::Client,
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
            })
        }
    }
}

/// Resumable HTTP Range download of the source media file into `dest`.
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
    let mut downloaded: u64 = 0;

    for attempt in 1..=5u32 {
        if *cancel_rx.borrow() {
            return Err(anyhow!("Job cancelled by user"));
        }

        let mut req = client
            .get(&url)
            .header(AUTHORIZATION, format!("Bearer {relay_token}"));
        if downloaded > 0 {
            req = req.header(RANGE, format!("bytes={downloaded}-"));
        }

        let resp = match req.send().await {
            Ok(r) => r,
            Err(e) if attempt < 5 => {
                warn!(attempt, error = %e, "Relay download request error; retrying");
                tokio::time::sleep(Duration::from_secs(attempt as u64)).await;
                continue;
            }
            Err(e) => return Err(anyhow!("Relay source download failed: {e}")),
        };

        let status = resp.status();
        if !status.is_success() && status.as_u16() != 206 {
            let body = resp.text().await.unwrap_or_default();
            return Err(anyhow!("Relay source download returned {status}: {body}"));
        }

        // If server returned 200 OK instead of 206 Partial Content, restart file from byte 0
        let append = downloaded > 0 && status.as_u16() == 206;
        if !append {
            downloaded = 0;
        }

        let mut file = if append {
            OpenOptions::new().append(true).open(dest).await?
        } else {
            fs::File::create(dest).await?
        };

        let mut stream = resp.bytes_stream();
        let mut stream_err = None;
        while let Some(chunk) = stream.next().await {
            if *cancel_rx.borrow() {
                return Err(anyhow!("Job cancelled by user"));
            }
            match chunk {
                Ok(bytes) => {
                    file.write_all(&bytes).await?;
                    downloaded += bytes.len() as u64;
                }
                Err(e) => {
                    stream_err = Some(e);
                    break;
                }
            }
        }
        file.flush().await?;

        if let Some(e) = stream_err {
            if attempt < 5 {
                warn!(attempt, downloaded, error = %e, "Relay stream interrupted; resuming via Range");
                tokio::time::sleep(Duration::from_secs(attempt as u64)).await;
                continue;
            }
            return Err(anyhow!("Relay source stream failed after retries: {e}"));
        }

        if expected_size > 0 && (downloaded as i64) < expected_size && attempt < 5 {
            warn!(attempt, downloaded, expected_size, "Short relay read; resuming via Range");
            tokio::time::sleep(Duration::from_secs(1)).await;
            continue;
        }
        return Ok(());
    }

    error!(job_id, "Exhausted relay source download retries");
    Err(anyhow!("Relay source download incomplete after retries"))
}

/// Stream encoded output file to the server via HTTP PUT without buffering in RAM.
async fn push_relay_output(
    client: &reqwest::Client,
    http_base: &str,
    job_id: &str,
    relay_token: &str,
    ext: &str,
    src: &Path,
    cancel_rx: &watch::Receiver<bool>,
) -> Result<()> {
    let url = format!("{http_base}/api/v1/relay/jobs/{job_id}/output?ext={ext}");
    let total_len = fs::metadata(src).await?.len();

    for attempt in 1..=3u32 {
        if *cancel_rx.borrow() {
            return Err(anyhow!("Job cancelled by user"));
        }
        let file = fs::File::open(src).await?;
        let body = reqwest::Body::wrap_stream(ReaderStream::new(file));

        let resp = client
            .put(&url)
            .header(AUTHORIZATION, format!("Bearer {relay_token}"))
            .header(CONTENT_LENGTH, total_len)
            .body(body)
            .send()
            .await;

        match resp {
            Ok(r) if r.status().is_success() => return Ok(()),
            Ok(r) => {
                let st = r.status();
                let txt = r.text().await.unwrap_or_default();
                if st.is_server_error() && attempt < 3 {
                    warn!(attempt, status = %st, "Relay upload transient error; retrying");
                    tokio::time::sleep(Duration::from_secs(attempt as u64)).await;
                    continue;
                }
                return Err(anyhow!("Relay output upload failed ({st}): {txt}"));
            }
            Err(e) if attempt < 3 => {
                warn!(attempt, error = %e, "Relay upload network error; retrying");
                tokio::time::sleep(Duration::from_secs(attempt as u64)).await;
            }
            Err(e) => return Err(anyhow!("Relay output upload failed: {e}")),
        }
    }

    Err(anyhow!("Relay output upload failed after retries"))
}
