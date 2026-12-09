use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use chrono::Utc;
use helm_core::{IntegrationKind, IntegrationTestResult, IntegrationWithSecret};
use hmac::{Hmac, Mac};
use serde_json::json;
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

const MAX_RESPONSE_BODY_BYTES: usize = 4096;

/// Redact secret path/query/userinfo components from webhook URLs (e.g. Discord/Slack bearer
/// URLs or URLs with query tokens) when presenting to non-admin users or persisting errors.
pub fn redact_integration_url(raw: &str, kind: IntegrationKind) -> String {
    let trimmed = raw.trim();
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return "•••".to_string();
    };
    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    // Strip any embedded userinfo (`user:pass@host`)
    let host_only = authority.rsplit('@').next().unwrap_or(authority);
    let has_userinfo = authority.contains('@');
    let has_query = path_and_query.contains('?');
    if matches!(kind, IntegrationKind::Discord | IntegrationKind::Slack)
        || has_userinfo
        || has_query
    {
        format!("{scheme}://{host_only}/•••")
    } else {
        format!("{scheme}://{host_only}{path_and_query}")
    }
}

/// Scrub any embedded raw URL or secret token from error strings before persisting to DB logs.
pub fn sanitize_integration_error(msg: &str, raw_url: &str, api_key: &str) -> String {
    let mut out = msg.to_string();
    let trimmed_url = raw_url.trim();
    if !trimmed_url.is_empty() && out.contains(trimmed_url) {
        let redacted = redact_integration_url(trimmed_url, IntegrationKind::Discord);
        out = out.replace(trimmed_url, &redacted);
    }
    let trimmed_key = api_key.trim();
    if trimmed_key.len() >= 4 && out.contains(trimmed_key) {
        out = out.replace(trimmed_key, "••••");
    }
    out.chars().take(400).collect()
}

fn validate_http_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim().trim_end_matches('/').to_string();
    if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
        return Err(anyhow!("Integration URL must start with http:// or https://"));
    }
    if trimmed.len() <= 8 {
        return Err(anyhow!("Integration URL is missing a hostname"));
    }
    Ok(trimmed)
}

fn build_client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("Helm-Media-Ops/0.1")
        .build()?)
}

async fn read_short_body(mut resp: reqwest::Response) -> String {
    let mut buf = Vec::new();
    while let Ok(Some(chunk)) = resp.chunk().await {
        let remaining = MAX_RESPONSE_BODY_BYTES.saturating_sub(buf.len());
        if remaining == 0 {
            break;
        }
        let take = remaining.min(chunk.len());
        buf.extend_from_slice(&chunk[..take]);
        if buf.len() >= MAX_RESPONSE_BODY_BYTES {
            break;
        }
    }
    String::from_utf8_lossy(&buf).chars().take(300).collect()
}

/// Test connectivity (or deliver a synthetic test ping for webhook-only targets) for a configured
/// integration.
pub async fn test_integration(integ: &IntegrationWithSecret) -> Result<IntegrationTestResult> {
    let base = validate_http_url(&integ.record.url)?;
    let client = build_client()?;
    let started = Instant::now();

    let res = match integ.record.kind {
        IntegrationKind::Sonarr => {
            if integ.api_key.trim().is_empty() {
                return Err(anyhow!("Sonarr requires an API key"));
            }
            let url = format!("{base}/api/v3/system/status");
            let resp = client
                .get(&url)
                .header("X-Api-Key", &integ.api_key)
                .send()
                .await?;
            let status = resp.status();
            let body = read_short_body(resp).await;
            if status.is_success() {
                let ver = serde_json::from_str::<serde_json::Value>(&body)
                    .ok()
                    .and_then(|v| v.get("version").and_then(|s| s.as_str()).map(str::to_string))
                    .unwrap_or_else(|| "connected".into());
                IntegrationTestResult {
                    ok: true,
                    status_code: Some(status.as_u16()),
                    message: format!("Connected to Sonarr ({ver})"),
                    duration_ms: started.elapsed().as_millis() as u64,
                }
            } else {
                IntegrationTestResult {
                    ok: false,
                    status_code: Some(status.as_u16()),
                    message: format!("Sonarr returned HTTP {status}: {body}"),
                    duration_ms: started.elapsed().as_millis() as u64,
                }
            }
        }
        IntegrationKind::Radarr => {
            if integ.api_key.trim().is_empty() {
                return Err(anyhow!("Radarr requires an API key"));
            }
            let url = format!("{base}/api/v3/system/status");
            let resp = client
                .get(&url)
                .header("X-Api-Key", &integ.api_key)
                .send()
                .await?;
            let status = resp.status();
            let body = read_short_body(resp).await;
            if status.is_success() {
                let ver = serde_json::from_str::<serde_json::Value>(&body)
                    .ok()
                    .and_then(|v| v.get("version").and_then(|s| s.as_str()).map(str::to_string))
                    .unwrap_or_else(|| "connected".into());
                IntegrationTestResult {
                    ok: true,
                    status_code: Some(status.as_u16()),
                    message: format!("Connected to Radarr ({ver})"),
                    duration_ms: started.elapsed().as_millis() as u64,
                }
            } else {
                IntegrationTestResult {
                    ok: false,
                    status_code: Some(status.as_u16()),
                    message: format!("Radarr returned HTTP {status}: {body}"),
                    duration_ms: started.elapsed().as_millis() as u64,
                }
            }
        }
        IntegrationKind::Plex => {
            if integ.api_key.trim().is_empty() {
                return Err(anyhow!("Plex requires an X-Plex-Token"));
            }
            let url = format!("{base}/library/sections");
            let resp = client
                .get(&url)
                .header("X-Plex-Token", &integ.api_key)
                .header("Accept", "application/json")
                .send()
                .await?;
            let status = resp.status();
            let body = read_short_body(resp).await;
            if status.is_success() {
                IntegrationTestResult {
                    ok: true,
                    status_code: Some(status.as_u16()),
                    message: "Connected to Plex Media Server".into(),
                    duration_ms: started.elapsed().as_millis() as u64,
                }
            } else {
                IntegrationTestResult {
                    ok: false,
                    status_code: Some(status.as_u16()),
                    message: format!("Plex returned HTTP {status}: {body}"),
                    duration_ms: started.elapsed().as_millis() as u64,
                }
            }
        }
        IntegrationKind::Jellyfin => {
            if integ.api_key.trim().is_empty() {
                return Err(anyhow!("Jellyfin requires an API key"));
            }
            let url = format!("{base}/System/Info");
            let resp = client
                .get(&url)
                .header("X-Emby-Token", &integ.api_key)
                .send()
                .await?;
            let status = resp.status();
            let body = read_short_body(resp).await;
            if status.is_success() {
                let server_name = serde_json::from_str::<serde_json::Value>(&body)
                    .ok()
                    .and_then(|v| {
                        v.get("ServerName")
                            .and_then(|s| s.as_str())
                            .map(str::to_string)
                    })
                    .unwrap_or_else(|| "Jellyfin".into());
                IntegrationTestResult {
                    ok: true,
                    status_code: Some(status.as_u16()),
                    message: format!("Connected to {server_name}"),
                    duration_ms: started.elapsed().as_millis() as u64,
                }
            } else {
                IntegrationTestResult {
                    ok: false,
                    status_code: Some(status.as_u16()),
                    message: format!("Jellyfin returned HTTP {status}: {body}"),
                    duration_ms: started.elapsed().as_millis() as u64,
                }
            }
        }
        IntegrationKind::Discord | IntegrationKind::Slack | IntegrationKind::Webhook => {
            match dispatch_integration(
                integ,
                "helm.integration.test",
                "Helm test notification",
                json!({
                    "integrationName": integ.record.name,
                    "test": true,
                }),
            )
            .await
            {
                Ok(msg) => IntegrationTestResult {
                    ok: true,
                    status_code: Some(200),
                    message: msg,
                    duration_ms: started.elapsed().as_millis() as u64,
                },
                Err(e) => IntegrationTestResult {
                    ok: false,
                    status_code: None,
                    message: e.to_string(),
                    duration_ms: started.elapsed().as_millis() as u64,
                },
            }
        }
    };

    Ok(res)
}

/// Dispatch an event or library refresh notification to a configured integration.
pub async fn dispatch_integration(
    integ: &IntegrationWithSecret,
    event_name: &str,
    summary: &str,
    payload: serde_json::Value,
) -> Result<String> {
    let base = validate_http_url(&integ.record.url)?;
    let client = build_client()?;

    match integ.record.kind {
        IntegrationKind::Sonarr => {
            if integ.api_key.trim().is_empty() {
                return Err(anyhow!("Sonarr integration '{}' is missing an API key", integ.record.name));
            }
            let command_name = integ
                .record
                .config
                .get("command")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("RescanSeries");
            let url = format!("{base}/api/v3/command");
            let resp = client
                .post(&url)
                .header("X-Api-Key", &integ.api_key)
                .json(&json!({ "name": command_name }))
                .send()
                .await?;
            if !resp.status().is_success() {
                let st = resp.status();
                let body = read_short_body(resp).await;
                return Err(anyhow!("Sonarr command '{command_name}' failed ({st}): {body}"));
            }
            Ok(format!("Triggered Sonarr '{command_name}'"))
        }
        IntegrationKind::Radarr => {
            if integ.api_key.trim().is_empty() {
                return Err(anyhow!("Radarr integration '{}' is missing an API key", integ.record.name));
            }
            let command_name = integ
                .record
                .config
                .get("command")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("RescanMovie");
            let url = format!("{base}/api/v3/command");
            let resp = client
                .post(&url)
                .header("X-Api-Key", &integ.api_key)
                .json(&json!({ "name": command_name }))
                .send()
                .await?;
            if !resp.status().is_success() {
                let st = resp.status();
                let body = read_short_body(resp).await;
                return Err(anyhow!("Radarr command '{command_name}' failed ({st}): {body}"));
            }
            Ok(format!("Triggered Radarr '{command_name}'"))
        }
        IntegrationKind::Plex => {
            if integ.api_key.trim().is_empty() {
                return Err(anyhow!("Plex integration '{}' is missing X-Plex-Token", integ.record.name));
            }
            let section = integ
                .record
                .config
                .get("sectionId")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("all");
            if section != "all" && !section.chars().all(|c| c.is_ascii_digit()) {
                return Err(anyhow!("Plex sectionId must be 'all' or numeric"));
            }
            let url = format!("{base}/library/sections/{section}/refresh");
            let resp = client
                .get(&url)
                .header("X-Plex-Token", &integ.api_key)
                .send()
                .await?;
            if !resp.status().is_success() {
                let st = resp.status();
                let body = read_short_body(resp).await;
                return Err(anyhow!("Plex refresh failed ({st}): {body}"));
            }
            Ok(format!("Triggered Plex library refresh (section={section})"))
        }
        IntegrationKind::Jellyfin => {
            if integ.api_key.trim().is_empty() {
                return Err(anyhow!("Jellyfin integration '{}' is missing an API key", integ.record.name));
            }
            let file_path = payload
                .get("filePath")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let (url, body_opt) = if let Some(path) = file_path {
                (
                    format!("{base}/Library/Media/Updated"),
                    Some(json!({
                        "Updates": [{ "Path": path, "UpdateType": "Modified" }]
                    })),
                )
            } else {
                (format!("{base}/Library/Refresh"), None)
            };
            let mut req = client.post(&url).header("X-Emby-Token", &integ.api_key);
            if let Some(body) = body_opt {
                req = req.json(&body);
            }
            let resp = req.send().await?;
            if !resp.status().is_success() {
                let st = resp.status();
                let body = read_short_body(resp).await;
                return Err(anyhow!("Jellyfin refresh failed ({st}): {body}"));
            }
            Ok("Triggered Jellyfin library update".into())
        }
        IntegrationKind::Discord => {
            let color = if event_name.contains("fail") || event_name.contains("corrupt") {
                0xEF4444u32 // rose
            } else if event_name.contains("stage") {
                0xF59E0Bu32 // amber
            } else {
                0x06B6D4u32 // cyan
            };
            let mut fields = vec![json!({ "name": "Event", "value": event_name, "inline": true })];
            if let Some(fname) = payload.get("fileName").and_then(|v| v.as_str()) {
                fields.push(json!({ "name": "File", "value": fname, "inline": true }));
            }
            if let Some(status) = payload.get("status").and_then(|v| v.as_str()) {
                fields.push(json!({ "name": "Status", "value": status, "inline": true }));
            }
            let body = json!({
                "username": "Helm",
                "embeds": [{
                    "title": "Helm Media Ops",
                    "description": summary,
                    "color": color,
                    "fields": fields,
                    "timestamp": Utc::now().to_rfc3339(),
                }]
            });
            let resp = client.post(&base).json(&body).send().await?;
            if !resp.status().is_success() {
                let st = resp.status();
                let txt = read_short_body(resp).await;
                return Err(anyhow!("Discord webhook failed ({st}): {txt}"));
            }
            Ok(format!("Sent Discord notification ({event_name})"))
        }
        IntegrationKind::Slack => {
            let body = json!({
                "text": format!("[Helm] {summary} ({event_name})"),
                "blocks": [
                    {
                        "type": "section",
                        "text": {
                            "type": "mrkdwn",
                            "text": format!("*Helm Media Ops* · `{event_name}`\n{summary}")
                        }
                    }
                ]
            });
            let resp = client.post(&base).json(&body).send().await?;
            if !resp.status().is_success() {
                let st = resp.status();
                let txt = read_short_body(resp).await;
                return Err(anyhow!("Slack webhook failed ({st}): {txt}"));
            }
            Ok(format!("Sent Slack notification ({event_name})"))
        }
        IntegrationKind::Webhook => {
            let envelope = json!({
                "event": event_name,
                "source": "helm",
                "summary": summary,
                "timestamp": Utc::now().to_rfc3339(),
                "data": payload,
            });
            let raw_body = serde_json::to_vec(&envelope)?;
            let mut req = client
                .post(&base)
                .header("Content-Type", "application/json")
                .header("X-Helm-Event", event_name);
            if !integ.api_key.trim().is_empty() {
                let mut mac = HmacSha256::new_from_slice(integ.api_key.as_bytes())
                    .map_err(|_| anyhow!("Invalid webhook signing secret"))?;
                mac.update(&raw_body);
                let sig = hex::encode(mac.finalize().into_bytes());
                req = req.header("X-Helm-Signature-256", format!("sha256={sig}"));
            }
            let resp = req.body(raw_body).send().await?;
            if !resp.status().is_success() {
                let st = resp.status();
                let txt = read_short_body(resp).await;
                return Err(anyhow!("Webhook failed ({st}): {txt}"));
            }
            Ok(format!("Delivered webhook ({event_name})"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use helm_core::IntegrationRecord;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn signed_webhook_sends_hmac_signature_header() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<String>();

        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let _ = tx.send(req);
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await;
        });

        let integ = IntegrationWithSecret {
            record: IntegrationRecord {
                id: "i1".into(),
                name: "Signed Hook".into(),
                kind: IntegrationKind::Webhook,
                enabled: true,
                url: format!("http://{addr}/hook"),
                has_api_key: true,
                api_key_hint: Some("••••cret".into()),
                events: vec!["on_job_completed".into()],
                config: json!({}),
                last_triggered_at: None,
                last_status: None,
                last_message: None,
                created_at: String::new(),
                updated_at: String::new(),
            },
            api_key: "my-hmac-secret".into(),
        };

        let msg = dispatch_integration(
            &integ,
            "on_job_completed",
            "Transcode done",
            json!({ "fileName": "clip.mkv" }),
        )
        .await
        .unwrap();
        assert!(msg.contains("Delivered webhook"));
        let raw_req = rx.await.unwrap();
        srv.await.unwrap();
        assert!(raw_req.to_ascii_lowercase().contains("x-helm-signature-256: sha256="));
        assert!(raw_req.to_ascii_lowercase().contains("x-helm-event: on_job_completed"));
    }
}
