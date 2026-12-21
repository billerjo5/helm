//! Safe allowlisted FFmpeg / HandBrakeCLI help console and catalog tuning advice.
use std::time::Duration;

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::process::Command;

use crate::{ApiError, ApiResult, AppState};

const MAX_OUTPUT_BYTES: usize = 256 * 1024;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HelpCommandRequest {
    pub tool: String,
    pub topic: String,
    #[serde(default)]
    pub target: Option<String>,
}

pub fn validate_target_name(raw: &str) -> Result<&str, ApiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 48 {
        return Err(ApiError::bad_request(
            "target must be 1–48 characters of ASCII letters, digits, or underscores",
        ));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(ApiError::bad_request(
            "target may only contain ASCII letters, digits, and underscores",
        ));
    }
    Ok(trimmed)
}

/// Strictly map `(tool, topic, target)` to a fixed binary name and argument vector.
/// Never passes user input to a shell or accepts arbitrary CLI flags.
pub fn resolve_allowlisted_help_command(
    req: &HelpCommandRequest,
) -> Result<(&'static str, Vec<String>), ApiError> {
    let tool = req.tool.trim().to_ascii_lowercase();
    let topic = req.topic.trim().to_ascii_lowercase();
    match (tool.as_str(), topic.as_str()) {
        ("ffmpeg", "version") => Ok(("ffmpeg", vec!["-version".into()])),
        ("ffmpeg", "help") => Ok(("ffmpeg", vec!["-h".into()])),
        ("ffmpeg", "encoders") => Ok(("ffmpeg", vec!["-hide_banner".into(), "-encoders".into()])),
        ("ffmpeg", "decoders") => Ok(("ffmpeg", vec!["-hide_banner".into(), "-decoders".into()])),
        ("ffmpeg", "hwaccels") => Ok(("ffmpeg", vec!["-hide_banner".into(), "-hwaccels".into()])),
        ("ffmpeg", "formats") => Ok(("ffmpeg", vec!["-hide_banner".into(), "-formats".into()])),
        ("ffmpeg", "filters") => Ok(("ffmpeg", vec!["-hide_banner".into(), "-filters".into()])),
        ("ffmpeg", "encoder_detail") => {
            let raw = req
                .target
                .as_deref()
                .ok_or_else(|| ApiError::bad_request("encoder_detail requires a target codec name"))?;
            let target = validate_target_name(raw)?;
            Ok((
                "ffmpeg",
                vec![
                    "-hide_banner".into(),
                    "-h".into(),
                    format!("encoder={target}"),
                ],
            ))
        }
        ("ffmpeg", "decoder_detail") => {
            let raw = req
                .target
                .as_deref()
                .ok_or_else(|| ApiError::bad_request("decoder_detail requires a target codec name"))?;
            let target = validate_target_name(raw)?;
            Ok((
                "ffmpeg",
                vec![
                    "-hide_banner".into(),
                    "-h".into(),
                    format!("decoder={target}"),
                ],
            ))
        }
        ("handbrake" | "handbrakecli", "version") => {
            Ok(("HandBrakeCLI", vec!["--version".into()]))
        }
        ("handbrake" | "handbrakecli", "help") => Ok(("HandBrakeCLI", vec!["--help".into()])),
        ("handbrake" | "handbrakecli", "presets") => {
            Ok(("HandBrakeCLI", vec!["--preset-list".into()]))
        }
        ("ffmpeg" | "handbrake" | "handbrakecli", _) => Err(ApiError::bad_request(
            "Unsupported help topic. Allowed ffmpeg topics: version, help, encoders, decoders, hwaccels, formats, filters, encoder_detail, decoder_detail. Allowed handbrake topics: version, help, presets.",
        )),
        _ => Err(ApiError::bad_request(
            "Unsupported tool. Only 'ffmpeg' and 'handbrake' help queries are permitted.",
        )),
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/system/help-command", post(run_help_command))
        .route("/system/tuning", get(get_catalog_tuning))
}

async fn run_help_command(Json(req): Json<HelpCommandRequest>) -> ApiResult<Value> {
    let (binary, args) = resolve_allowlisted_help_command(&req)?;
    let display_cmd = format!("{binary} {}", args.join(" "));

    let mut cmd = Command::new(binary);
    cmd.args(&args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    let output = match tokio::time::timeout(COMMAND_TIMEOUT, cmd.output()).await {
        Ok(Ok(out)) => out,
        Ok(Err(err)) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Json(json!({
                "tool": req.tool.trim().to_ascii_lowercase(),
                "topic": req.topic.trim().to_ascii_lowercase(),
                "command": display_cmd,
                "available": false,
                "exitCode": null,
                "truncated": false,
                "output": format!("{binary} is not installed or not on PATH on this host."),
            })));
        }
        Ok(Err(err)) => {
            return Err(ApiError::from(anyhow::anyhow!(
                "Failed to launch {binary}: {err}"
            )));
        }
        Err(_) => {
            return Err(ApiError(
                axum::http::StatusCode::GATEWAY_TIMEOUT,
                format!("{binary} help query timed out after {}s", COMMAND_TIMEOUT.as_secs()),
            ));
        }
    };

    let mut combined = output.stdout;
    if !output.stderr.is_empty() {
        if !combined.is_empty() {
            combined.push(b'\n');
        }
        combined.extend_from_slice(&output.stderr);
    }
    let truncated = combined.len() > MAX_OUTPUT_BYTES;
    if truncated {
        combined.truncate(MAX_OUTPUT_BYTES);
    }
    let text = String::from_utf8_lossy(&combined).into_owned();

    Ok(Json(json!({
        "tool": req.tool.trim().to_ascii_lowercase(),
        "topic": req.topic.trim().to_ascii_lowercase(),
        "command": display_cmd,
        "available": true,
        "exitCode": output.status.code(),
        "truncated": truncated,
        "output": text,
    })))
}

async fn get_catalog_tuning(State(state): State<AppState>) -> ApiResult<Value> {
    let summary = state
        .db
        .dashboard_summary(&state.version, state.started_at.elapsed().as_secs())
        .await?;
    let total_files = summary.total_files;
    let libraries_count = summary.libraries_count;
    let nodes_count = summary.online_nodes;
    let data_dir = state.data_dir.clone();
    let db_bytes = tokio::task::spawn_blocking(move || {
        let mut total = 0u64;
        for name in ["helm.db", "helm.db-wal", "helm.db-shm"] {
            if let Ok(meta) = std::fs::metadata(data_dir.join(name)) {
                total += meta.len();
            }
        }
        total
    })
    .await
    .unwrap_or(0);

    let (tier, recommended_refresh_secs, recommended_scanner_threads) = if total_files >= 100_000 {
        ("large", 30, 2)
    } else if total_files >= 25_000 {
        ("medium", 15, 4)
    } else {
        ("standard", 5, 4)
    };

    let mut recommendations = Vec::new();
    if total_files >= 100_000 {
        recommendations.push(json!({
            "id": "large-catalog-polling",
            "severity": "warn",
            "title": "Reduce dashboard polling frequency for 100k+ files",
            "detail": "Switch the Dashboard refresh interval to 30s or Manual to keep SQLite read latency low during heavy scans.",
        }));
        recommendations.push(json!({
            "id": "large-catalog-scanner",
            "severity": "warn",
            "title": "Cap scanner concurrency on network storage",
            "detail": "Set library scanner threads to 2–4 and prefer interval scans over recursive folder watchers on large NFS/SMB shares.",
        }));
        recommendations.push(json!({
            "id": "large-catalog-reports",
            "severity": "info",
            "title": "Prune historical job reports periodically",
            "detail": "Use Jobs & Logs bulk cleanup or `helm ctl jobs delete` to keep retained report disk usage bounded while preserving storage ledger totals.",
        }));
    } else if total_files >= 25_000 {
        recommendations.push(json!({
            "id": "medium-catalog-polling",
            "severity": "info",
            "title": "Consider a 15s dashboard refresh interval",
            "detail": "At 25k+ indexed files, widening dashboard polling reduces background SQLite read contention.",
        }));
    } else {
        recommendations.push(json!({
            "id": "standard-catalog",
            "severity": "ok",
            "title": "Catalog size is within standard defaults",
            "detail": "Default 5s dashboard polling and 4 scanner threads are well suited for your current media catalog. Additional large-catalog guidance activates automatically above 100,000 files.",
        }));
    }
    recommendations.push(json!({
        "id": "wal-backups",
        "severity": "info",
        "title": "Schedule hot SQLite backups",
        "detail": "Use System -> Scheduled Backups to take consistent WAL snapshots without pausing active transcodes.",
    }));

    Ok(Json(json!({
        "catalogTier": tier,
        "largeCatalogThreshold": 100_000,
        "totalFiles": total_files,
        "librariesCount": libraries_count,
        "onlineNodes": nodes_count,
        "dbBytes": db_bytes,
        "recommendedRefreshSecs": recommended_refresh_secs,
        "recommendedScannerThreads": recommended_scanner_threads,
        "recommendations": recommendations,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{auth, build_router, oidc, scanner::FolderWatchManager, AppState, BackupCoordinator};
    use axum::http::StatusCode;
    use helm_db::Database;
    use helm_worker::WorkerManager;
    use std::sync::Arc;
    use std::time::Instant;
    use tokio::sync::broadcast;

    #[test]
    fn allowlist_accepts_only_permitted_tools_topics_and_targets() {
        let (bin, args) = resolve_allowlisted_help_command(&HelpCommandRequest {
            tool: "ffmpeg".into(),
            topic: "version".into(),
            target: None,
        })
        .ok()
        .unwrap();
        assert_eq!(bin, "ffmpeg");
        assert_eq!(args, vec!["-version"]);

        let (bin, args) = resolve_allowlisted_help_command(&HelpCommandRequest {
            tool: "ffmpeg".into(),
            topic: "encoder_detail".into(),
            target: Some("hevc_nvenc".into()),
        })
        .ok()
        .unwrap();
        assert_eq!(bin, "ffmpeg");
        assert_eq!(args, vec!["-hide_banner", "-h", "encoder=hevc_nvenc"]);

        let (bin, args) = resolve_allowlisted_help_command(&HelpCommandRequest {
            tool: "handbrake".into(),
            topic: "presets".into(),
            target: None,
        })
        .ok()
        .unwrap();
        assert_eq!(bin, "HandBrakeCLI");
        assert_eq!(args, vec!["--preset-list"]);

        // Reject arbitrary tools, flags, and shell injection payloads.
        for bad in [
            HelpCommandRequest { tool: "sh".into(), topic: "version".into(), target: None },
            HelpCommandRequest { tool: "/bin/bash".into(), topic: "help".into(), target: None },
            HelpCommandRequest { tool: "ffmpeg".into(), topic: "-i /etc/passwd".into(), target: None },
            HelpCommandRequest { tool: "ffmpeg".into(), topic: "encoder_detail".into(), target: None },
            HelpCommandRequest { tool: "ffmpeg".into(), topic: "encoder_detail".into(), target: Some("libx264; id".into()) },
            HelpCommandRequest { tool: "ffmpeg".into(), topic: "encoder_detail".into(), target: Some("../etc/passwd".into()) },
            HelpCommandRequest { tool: "ffmpeg".into(), topic: "decoder_detail".into(), target: Some("-version".into()) },
            HelpCommandRequest { tool: "handbrake".into(), topic: "encoders".into(), target: None },
        ] {
            assert!(resolve_allowlisted_help_command(&bad).is_err(), "expected rejection for {bad:?}");
        }
    }

    #[tokio::test]
    async fn help_console_and_tuning_http_endpoints_work_and_reject_unsafe_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::connect(&dir.path().join("helm.db")).await.unwrap();
        let (events, _) = broadcast::channel(64);
        let workers = WorkerManager::new(
            db.clone(),
            events.clone(),
            dir.path().to_path_buf(),
            "0.1.0-test".into(),
        )
        .await
        .unwrap();
        let wake = workers.clone();
        let watchers = FolderWatchManager::new(
            db.clone(),
            events.clone(),
            Arc::new(move || wake.notify_work()),
            workers.clone(),
        );
        let state = AppState {
            auth_runtime: Default::default(),
            runtime: crate::runtime::RuntimeContext::for_tests(dir.path()),
            db,
            workers,
            watchers,
            events,
            data_dir: dir.path().to_path_buf(),
            web_dir: None,
            started_at: Instant::now(),
            version: "0.1.0-test".into(),
            login_limiter: auth::LoginRateLimiter::default(),
            backups: BackupCoordinator::default(),
            oidc_states: oidc::OidcStateStore::default(),
        };
        let app = build_router(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let client = reqwest::Client::new();

        // FFmpeg version help query succeeds.
        let ok: Value = client
            .post(format!("{base}/api/v1/system/help-command"))
            .json(&json!({"tool": "ffmpeg", "topic": "version"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ok["tool"], "ffmpeg");
        assert_eq!(ok["topic"], "version");
        assert_eq!(ok["command"], "ffmpeg -version");

        // HandBrake version returns structured response whether installed or not.
        let hb: Value = client
            .post(format!("{base}/api/v1/system/help-command"))
            .json(&json!({"tool": "handbrake", "topic": "version"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(hb["tool"], "handbrake");
        assert!(hb["output"].as_str().is_some());

        // Unsafe tool and unknown fields are rejected with 400.
        let bad_tool = client
            .post(format!("{base}/api/v1/system/help-command"))
            .json(&json!({"tool": "bash", "topic": "version"}))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_tool.status(), StatusCode::BAD_REQUEST);

        let bad_field = client
            .post(format!("{base}/api/v1/system/help-command"))
            .json(&json!({"tool": "ffmpeg", "topic": "version", "args": ["-i", "/etc/passwd"]}))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_field.status(), StatusCode::UNPROCESSABLE_ENTITY);

        // Catalog tuning endpoint returns tier and recommendations.
        let tuning: Value = client
            .get(format!("{base}/api/v1/system/tuning"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(tuning["catalogTier"], "standard");
        assert_eq!(tuning["largeCatalogThreshold"], 100_000);
        assert!(!tuning["recommendations"].as_array().unwrap().is_empty());
    }
}
