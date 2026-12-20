use std::io::SeekFrom;
use std::time::Duration;

use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::{SinkExt, StreamExt};
use helm_core::*;
use helm_worker::REMOTE_JOB_LEASE_SECS;
use serde::Deserialize;
use serde_json::json;
use tokio::fs::{self, File};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use helm_worker::bandwidth::paced_reader;
use tracing::{debug, warn};

use crate::{ApiError, AppState};

pub async fn node_ws_upgrade(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    peer: Option<axum::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_node_socket(socket, state, peer.map(|addr| addr.0.0)))
}

async fn handle_node_socket(socket: WebSocket, state: AppState, peer: Option<std::net::SocketAddr>) {
    let (mut ws_tx, mut ws_rx) = socket.split();

    // Expect Hello message within 15 seconds
    let hello_frame = tokio::time::timeout(Duration::from_secs(15), ws_rx.next()).await;
    let hello_msg = match hello_frame {
        Ok(Some(Ok(Message::Text(txt)))) => match serde_json::from_str::<NodeToServerMsg>(&txt) {
            Ok(m) => m,
            Err(e) => {
                let err = ServerToNodeMsg::AuthError {
                    message: format!("Invalid handshake JSON: {e}"),
                };
                let _ = ws_tx
                    .send(Message::Text(serde_json::to_string(&err).unwrap_or_default().into()))
                    .await;
                return;
            }
        },
        _ => return,
    };

    let (node_id_req, name, token, os, arch, version, storage_mode, capabilities, provision) = match hello_msg {
        NodeToServerMsg::Hello {
            node_id,
            name,
            token,
            os,
            arch,
            version,
            storage_mode,
            capabilities,
            provision,
        } => (
            node_id,
            name,
            token,
            os,
            arch,
            version,
            storage_mode,
            capabilities,
            provision,
        ),
        _ => {
            let err = ServerToNodeMsg::AuthError {
                message: "First WebSocket message must be Hello".to_string(),
            };
            let _ = ws_tx
                .send(Message::Text(serde_json::to_string(&err).unwrap_or_default().into()))
                .await;
            return;
        }
    };

    let compat = crate::system_ops::evaluate_node_version(&state.version, &version);
    if !compat.compatible {
        warn!(
            server_version = %state.version,
            node_version = %version,
            reason = %compat.reason,
            "Rejected remote node due to incompatible version"
        );
        let msg = ServerToNodeMsg::AuthError {
            message: compat.reason,
        };
        let _ = ws_tx
            .send(Message::Text(
                serde_json::to_string(&msg).unwrap_or_default().into(),
            ))
            .await;
        return;
    }

    let (node, issued_token, mut outbound_rx, mut shutdown_rx, session_id) = match state
        .workers
        .register_provisioned_node(
            node_id_req,
            name,
            token,
            os,
            arch,
            version,
            storage_mode,
            capabilities,
            provision,
        )
        .await
    {
        Ok(reg) => reg,
        Err(err) => {
            warn!(error = %err, "Rejected remote node WebSocket handshake");
            let msg = ServerToNodeMsg::AuthError {
                message: err.to_string(),
            };
            let _ = ws_tx
                .send(Message::Text(serde_json::to_string(&msg).unwrap_or_default().into()))
                .await;
            return;
        }
    };

    let node_id = node.id.clone();
    state.workers.record_session_peer(&node_id, session_id, peer).await;

    let welcome = ServerToNodeMsg::Welcome {
        node_id: node.id.clone(),
        node_token: issued_token,
        worker_limits: WorkerLimits {
            media_priority: helm_media::process_priority::media_priority(),
            ..node.worker_limits.clone()
        },
        path_mappings: node.path_mappings.clone(),
        storage_mode: node.storage_mode,
        paused: node.paused,
        lease_secs: REMOTE_JOB_LEASE_SECS,
    };
    if ws_tx
        .send(Message::Text(
            serde_json::to_string(&welcome).unwrap_or_default().into(),
        ))
        .await
        .is_err()
    {
        state.workers.unregister_remote_node(&node_id, session_id).await;
        return;
    }

    // Spawn outbound writer forwarding server commands and sending a clean Close frame
    // when the session is expired, superseded, or disconnected.
    let mut writer_shutdown = shutdown_rx.clone();
    let writer = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = writer_shutdown.changed() => {
                    if *writer_shutdown.borrow() {
                        let _ = ws_tx.send(Message::Close(None)).await;
                        break;
                    }
                }
                maybe_msg = outbound_rx.recv() => {
                    match maybe_msg {
                        Some(msg) => {
                            if let Ok(text) = serde_json::to_string(&msg) {
                                if ws_tx.send(Message::Text(text.into())).await.is_err() {
                                    break;
                                }
                            }
                        }
                        None => {
                            let _ = ws_tx.send(Message::Close(None)).await;
                            break;
                        }
                    }
                }
            }
        }
    });

    // Inbound message loop — also watches `shutdown_rx` so expired/superseded sessions
    // immediately close both WebSocket halves and force the remote worker to reconnect.
    loop {
        let frame = tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
                continue;
            }
            next = ws_rx.next() => match next {
                Some(f) => f,
                None => break,
            }
        };
        match frame {
            Ok(Message::Text(txt)) => {
                let parsed: NodeToServerMsg = match serde_json::from_str(&txt) {
                    Ok(m) => m,
                    Err(e) => {
                        debug!(node_id = %node_id, error = %e, "Ignoring malformed node message");
                        continue;
                    }
                };
                match parsed {
                    NodeToServerMsg::Heartbeat {
                        metrics,
                        active_job_ids,
                    } => {
                        state
                            .workers
                            .handle_remote_heartbeat(&node_id, session_id, metrics, active_job_ids)
                            .await;
                    }
                    NodeToServerMsg::JobProgress {
                        written_bytes,
                        job_id,
                        file_id,
                        progress_pct,
                        fps,
                        speed,
                        eta_secs,
                        current_step,
                        command_preview,
                    } => {
                        state
                            .workers
                            .handle_remote_job_progress(
                                &node_id,
                                session_id,
                                written_bytes,
                                &job_id,
                                &file_id,
                                progress_pct,
                                fps,
                                speed,
                                eta_secs,
                                current_step,
                                command_preview,
                            )
                            .await;
                    }
                    NodeToServerMsg::JobLog { job_id, lines } => {
                        state
                            .workers
                            .handle_remote_job_log(&node_id, &job_id, lines)
                            .await;
                    }
                    NodeToServerMsg::JobFinished { job_id, result } => {
                        // Spawn finalization so server-side ffprobe + atomic commit never blocks
                        // heartbeats or concurrent jobs on this WebSocket.
                        let workers = state.workers.clone();
                        let nid = node_id.clone();
                        tokio::spawn(async move {
                            workers.handle_remote_job_finished(&nid, job_id, result).await;
                        });
                    }
                    NodeToServerMsg::CapabilitiesUpdated { capabilities } => {
                        state
                            .workers
                            .handle_remote_capabilities_updated(&node_id, capabilities)
                            .await;
                    }
                    NodeToServerMsg::PathMappingTestResult { request_id, checks } => {
                        state
                            .workers
                            .handle_remote_path_mapping_test_result(&node_id, &request_id, checks)
                            .await;
                    }
                    NodeToServerMsg::Hello { .. } => {}
                }
            }
            Ok(Message::Close(_)) => break,
            Ok(Message::Ping(_)) | Ok(Message::Pong(_)) | Ok(Message::Binary(_)) => {}
            Err(e) => {
                debug!(node_id = %node_id, error = %e, "Remote node WebSocket closed with error");
                break;
            }
        }
    }

    writer.abort();
    state.workers.unregister_remote_node(&node_id, session_id).await;
}

// ─── HTTP Relay Endpoints (Bearer per-job token, zero-mount streaming) ───────

fn extract_bearer_token(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    raw.strip_prefix("Bearer ").map(str::trim)
}

fn parse_byte_range(header_val: &str, total_len: u64) -> Option<(u64, u64)> {
    let spec = header_val.trim().strip_prefix("bytes=")?;
    let (start_str, end_str) = spec.split_once('-')?;
    if total_len == 0 {
        return None;
    }
    if start_str.is_empty() {
        let suffix: u64 = end_str.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total_len.saturating_sub(suffix);
        return Some((start, total_len - 1));
    }
    let start: u64 = start_str.parse().ok()?;
    if start >= total_len {
        return None;
    }
    let end = if end_str.is_empty() {
        total_len - 1
    } else {
        end_str.parse::<u64>().ok()?.min(total_len - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

pub(crate) async fn relay_download_source(
    State(state): State<AppState>,
    AxumPath(job_id): AxumPath<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let Some(token) = extract_bearer_token(&headers) else {
        return Err(ApiError(
            StatusCode::UNAUTHORIZED,
            "Missing Bearer relay token".to_string(),
        ));
    };
    let (path, download) = state
        .workers
        .authorize_relay_source(&job_id, token)
        .await
        .map_err(|e| ApiError(StatusCode::UNAUTHORIZED, e.to_string()))?;

    let meta = fs::metadata(&path)
        .await
        .map_err(|e| ApiError::not_found(format!("Source file unavailable: {e}")))?;
    let total_len = meta.len();

    let mut file = File::open(&path)
        .await
        .map_err(|e| ApiError::not_found(format!("Failed to open source file: {e}")))?;

    if let Some(range_raw) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        let Some((start, end)) = parse_byte_range(range_raw, total_len) else {
            return Ok(Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{total_len}"))
                .body(Body::empty())
                .unwrap());
        };
        let len = end - start + 1;
        file.seek(SeekFrom::Start(start)).await?;
        let limited = file.take(len);
        let stream = paced_reader(limited, download);
        return Ok(Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(header::CONTENT_LENGTH, len.to_string())
            .header(
                header::CONTENT_RANGE,
                format!("bytes {start}-{end}/{total_len}"),
            )
            .body(Body::from_stream(stream))
            .unwrap());
    }

    let stream = paced_reader(file, download);
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_LENGTH, total_len.to_string())
        .body(Body::from_stream(stream))
        .unwrap())
}

#[derive(Deserialize, Default)]
pub struct RelayUploadQuery {
    pub ext: Option<String>,
}

pub(crate) async fn relay_upload_output(
    State(state): State<AppState>,
    AxumPath(job_id): AxumPath<String>,
    Query(q): Query<RelayUploadQuery>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<serde_json::Value>, ApiError> {
    let Some(token) = extract_bearer_token(&headers) else {
        return Err(ApiError(
            StatusCode::UNAUTHORIZED,
            "Missing Bearer relay token".to_string(),
        ));
    };

    let (upload_id, part_path, final_path) = state
        .workers
        .begin_relay_upload(&job_id, token, q.ext.as_deref())
        .await
        .map_err(|e| {
            let msg = e.to_string();
            let status = if msg.contains("finalizing") {
                StatusCode::CONFLICT
            } else {
                StatusCode::UNAUTHORIZED
            };
            ApiError(status, msg)
        })?;

    let mut out = match File::create(&part_path).await {
        Ok(f) => f,
        Err(e) => {
            state
                .workers
                .abort_relay_upload(&job_id, &upload_id, &part_path)
                .await;
            return Err(ApiError::from(e));
        }
    };
    let mut stream = body.into_data_stream();
    let mut written: u64 = 0;

    while let Some(chunk) = stream.next().await {
        match chunk {
            Ok(bytes) => {
                if let Err(e) = out.write_all(&bytes).await {
                    drop(out);
                    state
                        .workers
                        .abort_relay_upload(&job_id, &upload_id, &part_path)
                        .await;
                    return Err(ApiError::from(e));
                }
                written += bytes.len() as u64;
            }
            Err(e) => {
                drop(out);
                state
                    .workers
                    .abort_relay_upload(&job_id, &upload_id, &part_path)
                    .await;
                return Err(ApiError::bad_request(format!(
                    "Interrupted relay upload stream: {e}"
                )));
            }
        }
    }

    if let Err(e) = out.flush().await {
        drop(out);
        state
            .workers
            .abort_relay_upload(&job_id, &upload_id, &part_path)
            .await;
        return Err(ApiError::from(e));
    }
    drop(out);

    if written == 0 {
        state
            .workers
            .abort_relay_upload(&job_id, &upload_id, &part_path)
            .await;
        return Err(ApiError::bad_request("Relay upload body was empty"));
    }

    if let Some(expected_len) = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
    {
        if written != expected_len {
            state
                .workers
                .abort_relay_upload(&job_id, &upload_id, &part_path)
                .await;
            return Err(ApiError::bad_request(format!(
                "Incomplete relay upload: received {written} bytes, expected {expected_len}"
            )));
        }
    }

    state
        .workers
        .complete_relay_upload(&job_id, token, &upload_id, &part_path, final_path)
        .await
        .map_err(|e| {
            let msg = e.to_string();
            let status = if msg.contains("finalizing") {
                StatusCode::CONFLICT
            } else {
                StatusCode::UNAUTHORIZED
            };
            ApiError(status, msg)
        })?;

    Ok(Json(json!({
        "ok": true,
        "bytesWritten": written,
    })))
}
