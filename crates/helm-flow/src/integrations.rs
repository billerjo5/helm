use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use chrono::Utc;
use helm_core::{IntegrationKind, IntegrationTestResult, IntegrationWithSecret};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

const MAX_RESPONSE_BODY_BYTES: usize = 16384;

/// Compute the `X-Helm-Signature-256` header value (`sha256=<hex>`) for a raw payload body.
pub fn compute_webhook_signature(secret: &str, body: &[u8]) -> Result<String> {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes())
        .map_err(|_| anyhow!("Invalid webhook signing secret"))?;
    mac.update(body);
    let sig = hex::encode(mac.finalize().into_bytes());
    Ok(format!("sha256={sig}"))
}

/// Independently verify an `X-Helm-Signature-256` header (`sha256=<hex>`) against `secret` and
/// raw request `body` using constant-time MAC verification.
pub fn verify_webhook_signature(secret: &str, body: &[u8], signature_header: &str) -> bool {
    let Some(hex_sig) = signature_header.trim().strip_prefix("sha256=") else {
        return false;
    };
    let Ok(provided) = hex::decode(hex_sig.trim()) else {
        return false;
    };
    let Ok(mut mac) = HmacSha256::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(body);
    mac.verify_slice(&provided).is_ok()
}

/// Translate a path from `source_prefix` to `target_prefix` (preserving separators cleanly).
pub fn translate_path_prefix(path: &str, source_prefix: &str, target_prefix: &str) -> String {
    let p = path.trim();
    let src = source_prefix.trim().trim_end_matches(['/', '\\']);
    let dst = target_prefix.trim().trim_end_matches(['/', '\\']);
    if src.is_empty() || dst.is_empty() {
        return p.to_string();
    }
    if p == src {
        return dst.to_string();
    }
    if let Some(rest) = p.strip_prefix(src) {
        if rest.starts_with('/') || rest.starts_with('\\') {
            let use_backslash = dst.contains('\\') && !dst.contains('/');
            let normalized_rest = if use_backslash {
                rest.replace('/', "\\")
            } else {
                rest.replace('\\', "/")
            };
            return format!("{dst}{normalized_rest}");
        }
    }
    p.to_string()
}

/// Redact secret path/query/userinfo components from webhook URLs (e.g. Discord/Slack bearer
/// URLs or URLs with query tokens) when presenting to non-admin users or persisting errors.
pub fn redact_integration_url(raw: &str, kind: IntegrationKind) -> String {
    let Ok(url) = reqwest::Url::parse(raw.trim()) else {
        return "•••".to_string();
    };
    if !matches!(url.scheme(), "http" | "https") || url.host().is_none() {
        return "•••".to_string();
    }
    if matches!(
        kind,
        IntegrationKind::Discord
            | IntegrationKind::Slack
            | IntegrationKind::Apprise
            | IntegrationKind::Webhook
    ) || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        format!("{}/•••", url.origin().ascii_serialization())
    } else {
        raw.trim().to_string()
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
        return Err(anyhow!(
            "Integration URL must start with http:// or https://"
        ));
    }
    if trimmed.len() <= 8 {
        return Err(anyhow!("Integration URL is missing a hostname"));
    }
    Ok(trimmed)
}

fn build_client(timeout_secs: u64) -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs.clamp(1, 300)))
        .redirect(reqwest::redirect::Policy::none())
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
    String::from_utf8_lossy(&buf).chars().take(2048).collect()
}

/// Check whether an HTTP status code matches a specification such as `"200-299"`, `"200,201,204"`,
/// or `"200"`.
pub fn status_code_matches(status: u16, spec: &str) -> bool {
    let trimmed = spec.trim();
    let effective = if trimmed.is_empty() { "200-299" } else { trimmed };
    for part in effective.split(',') {
        let token = part.trim();
        if token.is_empty() {
            continue;
        }
        if let Some((start_s, end_s)) = token.split_once('-') {
            if let (Ok(start), Ok(end)) = (start_s.trim().parse::<u16>(), end_s.trim().parse::<u16>()) {
                if status >= start && status <= end {
                    return true;
                }
            }
        } else if let Ok(exact) = token.parse::<u16>() {
            if status == exact {
                return true;
            }
        }
    }
    false
}

/// Test connectivity (or deliver a synthetic test ping for webhook-only targets) for a configured
/// integration.
pub async fn test_integration(integ: &IntegrationWithSecret) -> Result<IntegrationTestResult> {
    let base = validate_http_url(&integ.record.url)?;
    let client = build_client(15)?;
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
                let ver = serde_json::from_str::<Value>(&body)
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
                let ver = serde_json::from_str::<Value>(&body)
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
                let server_name = serde_json::from_str::<Value>(&body)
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
        IntegrationKind::Discord
        | IntegrationKind::Slack
        | IntegrationKind::Webhook
        | IntegrationKind::Autoscan
        | IntegrationKind::Apprise => {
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
    payload: Value,
) -> Result<String> {
    let base = validate_http_url(&integ.record.url)?;
    let client = build_client(15)?;
    let custom_text = integ
        .record
        .config
        .get("customText")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match integ.record.kind {
        IntegrationKind::Sonarr => {
            if integ.api_key.trim().is_empty() {
                return Err(anyhow!(
                    "Sonarr integration '{}' is missing an API key",
                    integ.record.name
                ));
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
                return Err(anyhow!(
                    "Sonarr command '{command_name}' failed ({st}): {body}"
                ));
            }
            Ok(format!("Triggered Sonarr '{command_name}'"))
        }
        IntegrationKind::Radarr => {
            if integ.api_key.trim().is_empty() {
                return Err(anyhow!(
                    "Radarr integration '{}' is missing an API key",
                    integ.record.name
                ));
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
                return Err(anyhow!(
                    "Radarr command '{command_name}' failed ({st}): {body}"
                ));
            }
            Ok(format!("Triggered Radarr '{command_name}'"))
        }
        IntegrationKind::Plex => {
            if integ.api_key.trim().is_empty() {
                return Err(anyhow!(
                    "Plex integration '{}' is missing X-Plex-Token",
                    integ.record.name
                ));
            }
            let section = integ
                .record
                .config
                .get("sectionId")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("all");
            let source_prefix = integ
                .record
                .config
                .get("sourcePrefix")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let target_prefix = integ
                .record
                .config
                .get("targetPrefix")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let raw_file_path = payload
                .get("filePath")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let outcome = send_plex_refresh(&PlexRefreshConfig {
                base_url: base,
                token: integ.api_key.clone(),
                section_id: section.to_string(),
                file_path: raw_file_path.map(str::to_string),
                source_prefix: source_prefix.to_string(),
                target_prefix: target_prefix.to_string(),
            })
            .await?;
            Ok(outcome.message)
        }
        IntegrationKind::Jellyfin => {
            if integ.api_key.trim().is_empty() {
                return Err(anyhow!(
                    "Jellyfin integration '{}' is missing an API key",
                    integ.record.name
                ));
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
        IntegrationKind::Autoscan => {
            let mode = integ
                .record
                .config
                .get("mode")
                .and_then(|v| v.as_str())
                .unwrap_or("autoscan");
            let username = integ
                .record
                .config
                .get("username")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let source_prefix = integ
                .record
                .config
                .get("sourcePrefix")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let target_prefix = integ
                .record
                .config
                .get("targetPrefix")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let path = payload
                .get("filePath")
                .and_then(|v| v.as_str())
                .unwrap_or("/media/test");
            let outcome = send_autoscan_notification(&AutoscanConfig {
                base_url: base,
                mode: mode.to_string(),
                username: username.to_string(),
                secret: integ.api_key.clone(),
                file_path: path.to_string(),
                source_prefix: source_prefix.to_string(),
                target_prefix: target_prefix.to_string(),
            })
            .await?;
            Ok(outcome.message)
        }
        IntegrationKind::Apprise => {
            let urls = integ
                .record
                .config
                .get("urls")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let body_text = match custom_text {
                Some(ct) => format!("{ct}\n{summary}"),
                None => summary.to_string(),
            };
            let notify_type = if event_name.contains("fail") || event_name.contains("corrupt") {
                "failure"
            } else if event_name.contains("cancel")
                || event_name.contains("cache")
                || event_name.contains("staged")
            {
                "warning"
            } else if event_name.contains("success") || event_name.contains("completed") {
                "success"
            } else {
                "info"
            };
            let outcome = send_apprise_notification(&AppriseConfig {
                apprise_api_url: Some(base),
                urls: urls.to_string(),
                title: format!("Helm · {event_name}"),
                body: body_text,
                notify_type: notify_type.to_string(),
                auth_header: if integ.api_key.trim().is_empty() {
                    None
                } else {
                    Some(integ.api_key.clone())
                },
            })
            .await?;
            Ok(outcome.message)
        }
        IntegrationKind::Discord => {
            let color = if event_name.contains("fail")
                || event_name.contains("corrupt")
                || event_name.contains("cache_full")
            {
                0xEF4444u32 // rose
            } else if event_name.contains("stage")
                || event_name.contains("review")
                || event_name.contains("cancel")
                || event_name.contains("disconnect")
            {
                0xF59E0Bu32 // amber
            } else if event_name.contains("update") {
                0x8B5CF6u32 // violet
            } else if event_name.contains("success")
                || event_name.contains("completed")
                || event_name.contains("connect")
            {
                0x10B981u32 // emerald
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
            if let Some(node_id) = payload.get("nodeId").and_then(|v| v.as_str()) {
                fields.push(json!({ "name": "Node", "value": node_id, "inline": true }));
            }
            let description = match custom_text {
                Some(ct) => format!("{ct}\n\n{summary}"),
                None => summary.to_string(),
            };
            let mut body = json!({
                "username": "Helm",
                "embeds": [{
                    "title": "Helm Media Ops",
                    "description": description,
                    "color": color,
                    "fields": fields,
                    "timestamp": Utc::now().to_rfc3339(),
                }]
            });
            if let Some(ct) = custom_text {
                if let Some(obj) = body.as_object_mut() {
                    obj.insert("content".into(), json!(ct));
                }
            }
            let resp = client.post(&base).json(&body).send().await?;
            if !resp.status().is_success() {
                let st = resp.status();
                let txt = read_short_body(resp).await;
                return Err(anyhow!("Discord webhook failed ({st}): {txt}"));
            }
            Ok(format!("Sent Discord notification ({event_name})"))
        }
        IntegrationKind::Slack => {
            let full_summary = match custom_text {
                Some(ct) => format!("{ct}\n{summary}"),
                None => summary.to_string(),
            };
            let body = json!({
                "text": format!("[Helm] {full_summary} ({event_name})"),
                "blocks": [
                    {
                        "type": "section",
                        "text": {
                            "type": "mrkdwn",
                            "text": format!("*Helm Media Ops* · `{event_name}`\n{full_summary}")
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
            let mut envelope = json!({
                "event": event_name,
                "source": "helm",
                "summary": summary,
                "timestamp": Utc::now().to_rfc3339(),
                "data": payload,
            });
            if let Some(ct) = custom_text {
                if let Some(obj) = envelope.as_object_mut() {
                    obj.insert("customText".into(), json!(ct));
                }
            }
            let raw_body = serde_json::to_vec(&envelope)?;
            let mut req = client
                .post(&base)
                .header("Content-Type", "application/json")
                .header("X-Helm-Event", event_name);
            if let Some(headers_obj) = integ.record.config.get("headers").and_then(|v| v.as_object()) {
                for (k, v) in headers_obj {
                    if let Some(vs) = v.as_str() {
                        req = req.header(k.as_str(), vs);
                    }
                }
            }
            if !integ.api_key.trim().is_empty() {
                let sig_header = compute_webhook_signature(&integ.api_key, &raw_body)?;
                req = req.header("X-Helm-Signature-256", sig_header);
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

// ─── Flow & Media-Server Connector Helpers ───────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebRequestConfig {
    pub method: String,
    pub url: String,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    pub body: Option<String>,
    #[serde(default = "default_expected_status")]
    pub expected_status: String,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
}

fn default_expected_status() -> String {
    "200-299".into()
}

fn default_timeout_secs() -> u64 {
    15
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebRequestOutcome {
    pub status_code: u16,
    pub matched: bool,
    pub body: String,
    pub duration_ms: u64,
}

/// Execute a custom HTTP request (used by the `web_request` Flow block) and classify response
/// status against `expected_status` (e.g. `"200-299"`, `"200,204"`, `"200"`).
pub async fn execute_web_request(cfg: &WebRequestConfig) -> Result<WebRequestOutcome> {
    let url = validate_http_url(&cfg.url)?;
    let method = reqwest::Method::from_bytes(cfg.method.trim().to_ascii_uppercase().as_bytes())
        .map_err(|_| anyhow!("Unsupported HTTP method '{}'", cfg.method))?;
    let client = build_client(cfg.timeout_secs)?;
    let started = Instant::now();
    let mut req = client.request(method, &url);
    for (k, v) in &cfg.headers {
        if !k.trim().is_empty() {
            req = req.header(k.trim(), v.as_str());
        }
    }
    if let Some(body) = cfg.body.as_deref().filter(|s| !s.is_empty()) {
        if !cfg
            .headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("content-type"))
        {
            if serde_json::from_str::<Value>(body).is_ok() {
                req = req.header("Content-Type", "application/json");
            } else {
                req = req.header("Content-Type", "text/plain; charset=utf-8");
            }
        }
        req = req.body(body.to_string());
    }
    let resp = req.send().await?;
    let status = resp.status().as_u16();
    let body = read_short_body(resp).await;
    let matched = status_code_matches(status, &cfg.expected_status);
    Ok(WebRequestOutcome {
        status_code: status,
        matched,
        body,
        duration_ms: started.elapsed().as_millis() as u64,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArrNotifyConfig {
    /// `"radarr"` or `"sonarr"`
    pub arr: String,
    pub host: String,
    pub api_key: String,
    pub file_path: String,
    #[serde(default = "default_true_val")]
    pub refresh: bool,
    #[serde(default)]
    pub unmonitor: bool,
}

fn default_true_val() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArrNotifyOutcome {
    pub matched: bool,
    pub refreshed_ids: Vec<i64>,
    pub unmonitored_ids: Vec<i64>,
    pub message: String,
}

fn normalize_cmp_path(p: &str) -> String {
    p.trim().replace('\\', "/").to_ascii_lowercase()
}

/// Notify Radarr or Sonarr for a matching media file: resolves matching movie/series/episodes
/// (including multi-episode files sharing an episodeFileId), triggers refresh, and optionally
/// unmonitors every matched item.
pub async fn notify_radarr_or_sonarr(cfg: &ArrNotifyConfig) -> Result<ArrNotifyOutcome> {
    let base = validate_http_url(&cfg.host)?;
    if cfg.api_key.trim().is_empty() {
        return Err(anyhow!("{} requires an API key", cfg.arr));
    }
    let client = build_client(20)?;
    let arr = cfg.arr.trim().to_ascii_lowercase();
    let target_norm = normalize_cmp_path(&cfg.file_path);
    let target_name = Path::new(&cfg.file_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    match arr.as_str() {
        "radarr" => {
            let movies: Vec<Value> = client
                .get(format!("{base}/api/v3/movie"))
                .header("X-Api-Key", &cfg.api_key)
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            let matched_movies: Vec<Value> = movies
                .into_iter()
                .filter(|m| {
                    let movie_path = m
                        .get("path")
                        .and_then(|v| v.as_str())
                        .map(normalize_cmp_path)
                        .unwrap_or_default();
                    let file_path = m
                        .get("movieFile")
                        .and_then(|f| f.get("path"))
                        .and_then(|v| v.as_str())
                        .map(normalize_cmp_path)
                        .unwrap_or_default();
                    let rel_path = m
                        .get("movieFile")
                        .and_then(|f| f.get("relativePath"))
                        .and_then(|v| v.as_str())
                        .map(normalize_cmp_path)
                        .unwrap_or_default();
                    (!file_path.is_empty() && file_path == target_norm)
                        || (!movie_path.is_empty()
                            && (target_norm == movie_path
                                || target_norm.starts_with(&format!("{movie_path}/"))))
                        || (!target_name.is_empty() && rel_path.ends_with(&target_name))
                })
                .collect();

            if matched_movies.is_empty() {
                return Ok(ArrNotifyOutcome {
                    matched: false,
                    refreshed_ids: vec![],
                    unmonitored_ids: vec![],
                    message: format!("No matching Radarr movie found for '{}'", cfg.file_path),
                });
            }

            let movie_ids: Vec<i64> = matched_movies
                .iter()
                .filter_map(|m| m.get("id").and_then(|v| v.as_i64()))
                .collect();

            let mut refreshed_ids = Vec::new();
            if cfg.refresh && !movie_ids.is_empty() {
                client
                    .post(format!("{base}/api/v3/command"))
                    .header("X-Api-Key", &cfg.api_key)
                    .json(&json!({
                        "name": "RefreshMovie",
                        "movieIds": movie_ids,
                    }))
                    .send()
                    .await?
                    .error_for_status()?;
                refreshed_ids = movie_ids.clone();
            }

            let mut unmonitored_ids = Vec::new();
            if cfg.unmonitor {
                for mut movie in matched_movies {
                    if let Some(id) = movie.get("id").and_then(|v| v.as_i64()) {
                        if let Some(obj) = movie.as_object_mut() {
                            obj.insert("monitored".into(), json!(false));
                        }
                        client
                            .put(format!("{base}/api/v3/movie/{id}"))
                            .header("X-Api-Key", &cfg.api_key)
                            .json(&movie)
                            .send()
                            .await?
                            .error_for_status()?;
                        unmonitored_ids.push(id);
                    }
                }
            }

            Ok(ArrNotifyOutcome {
                matched: true,
                refreshed_ids: refreshed_ids.clone(),
                unmonitored_ids: unmonitored_ids.clone(),
                message: format!(
                    "Radarr matched {} movie(s) (refreshed: {}, unmonitored: {})",
                    movie_ids.len(),
                    refreshed_ids.len(),
                    unmonitored_ids.len()
                ),
            })
        }
        "sonarr" => {
            let series_list: Vec<Value> = client
                .get(format!("{base}/api/v3/series"))
                .header("X-Api-Key", &cfg.api_key)
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            let matched_series: Vec<&Value> = series_list
                .iter()
                .filter(|s| {
                    let spath = s
                        .get("path")
                        .and_then(|v| v.as_str())
                        .map(normalize_cmp_path)
                        .unwrap_or_default();
                    !spath.is_empty()
                        && (target_norm == spath || target_norm.starts_with(&format!("{spath}/")))
                })
                .collect();

            if matched_series.is_empty() {
                return Ok(ArrNotifyOutcome {
                    matched: false,
                    refreshed_ids: vec![],
                    unmonitored_ids: vec![],
                    message: format!("No matching Sonarr series found for '{}'", cfg.file_path),
                });
            }

            let mut refreshed_ids = Vec::new();
            let mut unmonitored_ids = Vec::new();

            for series in matched_series {
                let Some(series_id) = series.get("id").and_then(|v| v.as_i64()) else {
                    continue;
                };

                // Look up episode files & episodes to handle multi-episode files accurately
                let ep_files: Vec<Value> = client
                    .get(format!("{base}/api/v3/episodefile?seriesId={series_id}"))
                    .header("X-Api-Key", &cfg.api_key)
                    .send()
                    .await?
                    .error_for_status()?
                    .json()
                    .await
                    .unwrap_or_default();

                let matched_file_ids: Vec<i64> = ep_files
                    .iter()
                    .filter(|ef| {
                        let p = ef
                            .get("path")
                            .and_then(|v| v.as_str())
                            .map(normalize_cmp_path)
                            .unwrap_or_default();
                        let rp = ef
                            .get("relativePath")
                            .and_then(|v| v.as_str())
                            .map(normalize_cmp_path)
                            .unwrap_or_default();
                        p == target_norm || (!target_name.is_empty() && rp.ends_with(&target_name))
                    })
                    .filter_map(|ef| ef.get("id").and_then(|v| v.as_i64()))
                    .collect();

                if cfg.refresh {
                    client
                        .post(format!("{base}/api/v3/command"))
                        .header("X-Api-Key", &cfg.api_key)
                        .json(&json!({
                            "name": "RefreshSeries",
                            "seriesId": series_id,
                        }))
                        .send()
                        .await?
                        .error_for_status()?;
                    refreshed_ids.push(series_id);
                }

                if cfg.unmonitor {
                    let episodes: Vec<Value> = client
                        .get(format!("{base}/api/v3/episode?seriesId={series_id}"))
                        .header("X-Api-Key", &cfg.api_key)
                        .send()
                        .await?
                        .error_for_status()?
                        .json()
                        .await
                        .unwrap_or_default();

                    let ep_ids: Vec<i64> = episodes
                        .iter()
                        .filter(|ep| {
                            if !matched_file_ids.is_empty() {
                                ep.get("episodeFileId")
                                    .and_then(|v| v.as_i64())
                                    .is_some_and(|fid| matched_file_ids.contains(&fid))
                            } else {
                                // Fallback: match episodeFile.path if embedded
                                ep.get("episodeFile")
                                    .and_then(|f| f.get("path"))
                                    .and_then(|v| v.as_str())
                                    .map(normalize_cmp_path)
                                    .is_some_and(|p| p == target_norm)
                            }
                        })
                        .filter_map(|ep| ep.get("id").and_then(|v| v.as_i64()))
                        .collect();

                    if !ep_ids.is_empty() {
                        client
                            .put(format!("{base}/api/v3/episode/monitor"))
                            .header("X-Api-Key", &cfg.api_key)
                            .json(&json!({
                                "episodeIds": ep_ids,
                                "monitored": false,
                            }))
                            .send()
                            .await?
                            .error_for_status()?;
                        unmonitored_ids.extend(ep_ids);
                    }
                }
            }

            Ok(ArrNotifyOutcome {
                matched: true,
                refreshed_ids: refreshed_ids.clone(),
                unmonitored_ids: unmonitored_ids.clone(),
                message: format!(
                    "Sonarr refreshed {} series and unmonitored {} episode(s)",
                    refreshed_ids.len(),
                    unmonitored_ids.len()
                ),
            })
        }
        other => Err(anyhow!(
            "Unsupported arr target '{other}'; expected 'radarr' or 'sonarr'"
        )),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RadarrAddMovieConfig {
    pub host: String,
    pub api_key: String,
    pub term: String,
    pub root_folder_path: String,
    #[serde(default = "default_quality_profile")]
    pub quality_profile_id: i64,
    #[serde(default = "default_true_val")]
    pub monitored: bool,
    #[serde(default)]
    pub search_for_movie: bool,
}

fn default_quality_profile() -> i64 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RadarrAddMovieOutcome {
    pub created: bool,
    pub already_exists: bool,
    pub movie_id: Option<i64>,
    pub tmdb_id: Option<i64>,
    pub title: String,
    pub message: String,
}

/// Look up a movie in Radarr and add it if it is not already tracked (`add_to_radarr`).
pub async fn add_movie_to_radarr(cfg: &RadarrAddMovieConfig) -> Result<RadarrAddMovieOutcome> {
    let base = validate_http_url(&cfg.host)?;
    if cfg.api_key.trim().is_empty() {
        return Err(anyhow!("Radarr requires an API key"));
    }
    let term = cfg.term.trim();
    if term.is_empty() {
        return Err(anyhow!("Search term / movie title is required"));
    }
    let client = build_client(20)?;

    let lookup_url = reqwest::Url::parse_with_params(
        &format!("{base}/api/v3/movie/lookup"),
        &[("term", term)],
    )?;
    let candidates: Vec<Value> = client
        .get(lookup_url)
        .header("X-Api-Key", &cfg.api_key)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let first = candidates
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("Radarr lookup found no movie matching '{term}'"))?;

    let tmdb_id = first.get("tmdbId").and_then(|v| v.as_i64());
    let title = first
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or(term)
        .to_string();

    // Check existing library to avoid duplicate insert
    let existing: Vec<Value> = client
        .get(format!("{base}/api/v3/movie"))
        .header("X-Api-Key", &cfg.api_key)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await
        .unwrap_or_default();

    if let Some(found) = existing.iter().find(|m| {
        tmdb_id.is_some() && m.get("tmdbId").and_then(|v| v.as_i64()) == tmdb_id
    }) {
        let movie_id = found.get("id").and_then(|v| v.as_i64());
        return Ok(RadarrAddMovieOutcome {
            created: false,
            already_exists: true,
            movie_id,
            tmdb_id,
            title: title.clone(),
            message: format!("Movie '{title}' already exists in Radarr"),
        });
    }

    let mut payload = first;
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("qualityProfileId".into(), json!(cfg.quality_profile_id));
        obj.insert("rootFolderPath".into(), json!(cfg.root_folder_path));
        obj.insert("monitored".into(), json!(cfg.monitored));
        obj.insert(
            "addOptions".into(),
            json!({ "searchForMovie": cfg.search_for_movie }),
        );
    }

    let created: Value = client
        .post(format!("{base}/api/v3/movie"))
        .header("X-Api-Key", &cfg.api_key)
        .json(&payload)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    let movie_id = created.get("id").and_then(|v| v.as_i64());
    Ok(RadarrAddMovieOutcome {
        created: true,
        already_exists: false,
        movie_id,
        tmdb_id,
        title: title.clone(),
        message: format!("Added movie '{title}' to Radarr"),
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppriseConfig {
    /// Optional HTTP Apprise API URL (e.g. `http://127.0.0.1:8000/notify`).
    /// If omitted, checks whether `urls` is an HTTP Apprise endpoint or invokes local `apprise` CLI.
    pub apprise_api_url: Option<String>,
    /// Comma/newline-separated Apprise destination URLs (e.g. `discord://...`, `tgram://...`)
    pub urls: String,
    pub title: String,
    pub body: String,
    #[serde(default = "default_apprise_type")]
    pub notify_type: String,
    pub auth_header: Option<String>,
}

fn default_apprise_type() -> String {
    "info".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppriseOutcome {
    pub transport: String,
    pub status_code: Option<u16>,
    pub message: String,
}

/// Deliver a notification via an Apprise HTTP API endpoint (or local `apprise` CLI binary).
pub async fn send_apprise_notification(cfg: &AppriseConfig) -> Result<AppriseOutcome> {
    let api_url = cfg
        .apprise_api_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let u = cfg.urls.trim();
            if u.starts_with("http://") || u.starts_with("https://") {
                Some(u)
            } else {
                None
            }
        });

    if let Some(raw_url) = api_url {
        let endpoint = validate_http_url(raw_url)?;
        let client = build_client(15)?;
        let mut payload = json!({
            "title": cfg.title,
            "body": cfg.body,
            "type": if cfg.notify_type.trim().is_empty() { "info" } else { cfg.notify_type.trim() },
        });
        let urls_trimmed = cfg.urls.trim();
        if !urls_trimmed.is_empty() && urls_trimmed != raw_url {
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("urls".into(), json!(urls_trimmed));
            }
        }
        let mut req = client.post(&endpoint).json(&payload);
        if let Some(auth) = cfg.auth_header.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            req = req.header("Authorization", auth);
        }
        let resp = req.send().await?;
        let status = resp.status();
        let text = read_short_body(resp).await;
        if !status.is_success() {
            return Err(anyhow!("Apprise HTTP adapter failed ({status}): {text}"));
        }
        return Ok(AppriseOutcome {
            transport: "http".into(),
            status_code: Some(status.as_u16()),
            message: format!("Delivered Apprise notification via HTTP ({})", status.as_u16()),
        });
    }

    let targets: Vec<&str> = cfg
        .urls
        .split(['\n', ','])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if targets.is_empty() {
        return Err(anyhow!(
            "Apprise requires either an appriseApiUrl or at least one Apprise target URL"
        ));
    }

    let mut cmd = tokio::process::Command::new("apprise");
    cmd.arg("-t")
        .arg(&cfg.title)
        .arg("-b")
        .arg(&cfg.body)
        .arg("-n")
        .arg(if cfg.notify_type.trim().is_empty() {
            "info"
        } else {
            cfg.notify_type.trim()
        });
    for t in &targets {
        cmd.arg(t);
    }
    let output = cmd.output().await.map_err(|e| {
        anyhow!("Failed to execute local 'apprise' CLI (install apprise or set appriseApiUrl): {e}")
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow!(
            "Apprise CLI exited with {}: {}",
            output.status,
            stderr.trim()
        ));
    }
    Ok(AppriseOutcome {
        transport: "cli".into(),
        status_code: None,
        message: format!("Delivered Apprise notification via CLI ({} target(s))", targets.len()),
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlexRefreshConfig {
    pub base_url: String,
    pub token: String,
    #[serde(default = "default_plex_section")]
    pub section_id: String,
    pub file_path: Option<String>,
    #[serde(default)]
    pub source_prefix: String,
    #[serde(default)]
    pub target_prefix: String,
}

fn default_plex_section() -> String {
    "all".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlexRefreshOutcome {
    pub translated_path: Option<String>,
    pub request_url: String,
    pub message: String,
}

/// Request a Plex section refresh, optionally scoped to a translated parent directory path.
pub async fn send_plex_refresh(cfg: &PlexRefreshConfig) -> Result<PlexRefreshOutcome> {
    let base = validate_http_url(&cfg.base_url)?;
    if cfg.token.trim().is_empty() {
        return Err(anyhow!("Plex refresh requires X-Plex-Token"));
    }
    let section = cfg.section_id.trim();
    let section = if section.is_empty() { "all" } else { section };
    if section != "all" && !section.chars().all(|c| c.is_ascii_digit()) {
        return Err(anyhow!("Plex sectionId must be 'all' or numeric"));
    }
    let translated_path = cfg.file_path.as_deref().map(|fp| {
        let raw_dir = Path::new(fp)
            .parent()
            .and_then(|p| p.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(fp);
        translate_path_prefix(raw_dir, &cfg.source_prefix, &cfg.target_prefix)
    });

    let mut url = reqwest::Url::parse(&format!("{base}/library/sections/{section}/refresh"))?;
    if let Some(tp) = translated_path.as_deref().filter(|s| !s.is_empty()) {
        url.query_pairs_mut().append_pair("path", tp);
    }

    let client = build_client(15)?;
    let resp = client
        .get(url.clone())
        .header("X-Plex-Token", cfg.token.trim())
        .send()
        .await?;
    if !resp.status().is_success() {
        let st = resp.status();
        let body = read_short_body(resp).await;
        return Err(anyhow!("Plex refresh failed ({st}): {body}"));
    }
    let msg = match &translated_path {
        Some(tp) => format!("Triggered Plex refresh (section={section}, path={tp})"),
        None => format!("Triggered Plex library refresh (section={section})"),
    };
    Ok(PlexRefreshOutcome {
        translated_path,
        request_url: url.to_string(),
        message: msg,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoscanConfig {
    pub base_url: String,
    /// `"autoscan"` (modern `/triggers/manual?dir=...` with optional Basic Auth) or
    /// `"plex_autoscan"` (legacy `POST /{secret}` with `{"eventType":"Manual","filepath":...}`).
    #[serde(default = "default_autoscan_mode")]
    pub mode: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub secret: String,
    pub file_path: String,
    #[serde(default)]
    pub source_prefix: String,
    #[serde(default)]
    pub target_prefix: String,
}

fn default_autoscan_mode() -> String {
    "autoscan".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoscanOutcome {
    pub translated_path: String,
    pub status_code: u16,
    pub message: String,
}

/// Trigger either modern Autoscan (`/triggers/manual?dir=...` with Basic Auth / token) or
/// Plex Autoscan (`POST /{webhook_key}` JSON `{"eventType":"Manual","filepath":...}`).
pub async fn send_autoscan_notification(cfg: &AutoscanConfig) -> Result<AutoscanOutcome> {
    let base = validate_http_url(&cfg.base_url)?;
    let client = build_client(15)?;
    let translated_file =
        translate_path_prefix(&cfg.file_path, &cfg.source_prefix, &cfg.target_prefix);

    let mode = cfg.mode.trim().to_ascii_lowercase();
    if mode == "plex_autoscan" || mode == "plex-autoscan" || mode == "migz" {
        let endpoint = if cfg.secret.trim().is_empty() {
            base
        } else {
            format!("{base}/{}", cfg.secret.trim())
        };
        let resp = client
            .post(&endpoint)
            .json(&json!({
                "eventType": "Manual",
                "filepath": translated_file,
            }))
            .send()
            .await?;
        let st = resp.status();
        if !st.is_success() {
            let body = read_short_body(resp).await;
            return Err(anyhow!("Plex Autoscan failed ({st}): {body}"));
        }
        return Ok(AutoscanOutcome {
            translated_path: translated_file.clone(),
            status_code: st.as_u16(),
            message: format!("Notified Plex Autoscan for '{translated_file}'"),
        });
    }

    // Modern Autoscan: POST /triggers/manual?dir=<dir>
    let dir = Path::new(&translated_file)
        .parent()
        .and_then(|p| p.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&translated_file);
    let mut url = reqwest::Url::parse(&format!("{base}/triggers/manual"))?;
    url.query_pairs_mut().append_pair("dir", dir);

    let mut req = client.post(url);
    if !cfg.username.trim().is_empty() {
        req = req.basic_auth(cfg.username.trim(), Some(cfg.secret.trim()));
    } else if !cfg.secret.trim().is_empty() {
        req = req.header("X-Api-Key", cfg.secret.trim());
    }
    let resp = req.send().await?;
    let st = resp.status();
    if !st.is_success() {
        let body = read_short_body(resp).await;
        return Err(anyhow!("Autoscan trigger failed ({st}): {body}"));
    }
    Ok(AutoscanOutcome {
        translated_path: dir.to_string(),
        status_code: st.as_u16(),
        message: format!("Triggered Autoscan for '{dir}'"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use helm_core::IntegrationRecord;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn read_http_request(sock: &mut tokio::net::TcpStream) -> (String, String, Vec<u8>) {
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        let mut header_end = None;
        let mut content_len = 0usize;
        loop {
            let n = sock.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
            if header_end.is_none() {
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = Some(pos + 4);
                    let hdrs = String::from_utf8_lossy(&raw[..pos]);
                    for line in hdrs.lines() {
                        if let Some((k, v)) = line.split_once(':') {
                            if k.eq_ignore_ascii_case("content-length") {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                }
            }
            if let Some(end) = header_end {
                if raw.len() >= end + content_len {
                    break;
                }
            }
        }
        let end = header_end.unwrap_or(raw.len());
        let header_str = String::from_utf8_lossy(&raw[..end]).to_string();
        let first_line = header_str.lines().next().unwrap_or("").to_string();
        let body = raw[end..].to_vec();
        (first_line, header_str, body)
    }

    #[test]
    fn url_redaction_hides_query_only_urls_and_webhook_paths() {
        assert_eq!(
            redact_integration_url("https://example.invalid?key=secret", IntegrationKind::Sonarr),
            "https://example.invalid/•••"
        );
        assert_eq!(
            redact_integration_url("https://example.invalid/hooks/secret", IntegrationKind::Webhook),
            "https://example.invalid/•••"
        );
    }

    #[tokio::test]
    async fn authenticated_integration_requests_do_not_follow_redirects() {
        use tokio::io::AsyncWriteExt;

        let first = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let second = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let first_url = format!("http://{}", first.local_addr().unwrap());
        let destination = second.local_addr().unwrap();
        let mock = tokio::spawn(async move {
            let (mut socket, _) = first.accept().await.unwrap();
            let (_, headers, _) = read_http_request(&mut socket).await;
            assert!(headers.to_ascii_lowercase().contains("x-api-key: test-key"));
            socket.write_all(
                format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{destination}/\r\nContent-Length: 0\r\n\r\n").as_bytes()
            ).await.unwrap();
        });

        let response = build_client(1).unwrap().get(first_url)
            .header("X-Api-Key", "test-key").send().await.unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::TEMPORARY_REDIRECT);
        assert!(tokio::time::timeout(Duration::from_millis(100), second.accept()).await.is_err());
        mock.await.unwrap();
    }

    #[tokio::test]
    async fn signed_webhook_sends_and_independently_verifies_hmac_signature() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<(String, Vec<u8>)>();

        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (_, headers, body) = read_http_request(&mut sock).await;
            let _ = tx.send((headers, body));
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await;
        });

        let secret = "my-hmac-secret-for-independent-check";
        let integ = IntegrationWithSecret {
            record: IntegrationRecord {
                id: "i1".into(),
                name: "Signed Hook".into(),
                kind: IntegrationKind::Webhook,
                enabled: true,
                url: format!("http://{addr}/hook"),
                has_api_key: true,
                api_key_hint: Some("••••heck".into()),
                events: vec!["on_job_completed".into()],
                config: json!({ "customText": "Cluster: homelab-west\nEnv: staging" }),
                last_triggered_at: None,
                last_status: None,
                last_message: None,
                created_at: String::new(),
                updated_at: String::new(),
            },
            api_key: secret.into(),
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
        let (headers, body) = rx.await.unwrap();
        srv.await.unwrap();

        let sig_header = headers
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case("x-helm-signature-256")
                    .then(|| v.trim().to_string())
            })
            .expect("X-Helm-Signature-256 header missing");
        assert!(verify_webhook_signature(secret, &body, &sig_header));
        assert!(!verify_webhook_signature("wrong-secret", &body, &sig_header));

        let parsed: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed["event"], "on_job_completed");
        assert_eq!(parsed["customText"], "Cluster: homelab-west\nEnv: staging");
    }

    #[tokio::test]
    async fn discord_includes_multiline_deployment_context() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<Vec<u8>>();

        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (_, _, body) = read_http_request(&mut sock).await;
            let _ = tx.send(body);
            let _ = sock
                .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                .await;
        });

        let integ = IntegrationWithSecret {
            record: IntegrationRecord {
                id: "d1".into(),
                name: "Discord Ops".into(),
                kind: IntegrationKind::Discord,
                enabled: true,
                url: format!("http://{addr}/api/webhooks/123/abc"),
                has_api_key: false,
                api_key_hint: None,
                events: vec!["on_server_started".into()],
                config: json!({ "customText": "Node: rack-01\nRegion: us-east" }),
                last_triggered_at: None,
                last_status: None,
                last_message: None,
                created_at: String::new(),
                updated_at: String::new(),
            },
            api_key: String::new(),
        };

        dispatch_integration(&integ, "on_server_started", "Helm started", json!({}))
            .await
            .unwrap();
        let body = rx.await.unwrap();
        srv.await.unwrap();
        let parsed: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed["content"], "Node: rack-01\nRegion: us-east");
        let desc = parsed["embeds"][0]["description"].as_str().unwrap();
        assert!(desc.contains("Node: rack-01\nRegion: us-east"));
        assert!(desc.contains("Helm started"));
    }

    #[tokio::test]
    async fn web_request_routes_404_to_unmatched() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut sock).await;
            let _ = sock
                .write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nnot found",
                )
                .await;
        });

        let out = execute_web_request(&WebRequestConfig {
            method: "GET".into(),
            url: format!("http://{addr}/missing"),
            headers: HashMap::new(),
            body: None,
            expected_status: "200-299".into(),
            timeout_secs: 5,
        })
        .await
        .unwrap();
        srv.await.unwrap();
        assert_eq!(out.status_code, 404);
        assert!(!out.matched);
        assert_eq!(out.body, "not found");
    }

    #[tokio::test]
    async fn notify_sonarr_multi_episode_refreshes_and_unmonitors_all_matches() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let seen_srv = seen.clone();

        let srv = tokio::spawn(async move {
            for _ in 0..5 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (first_line, _, body) = read_http_request(&mut sock).await;
                let body_str = String::from_utf8_lossy(&body).to_string();
                seen_srv.lock().unwrap().push((first_line.clone(), body_str));

                let resp_body = if first_line.starts_with("GET /api/v3/series ") {
                    r#"[{"id":42,"title":"Show","path":"/media/tv/Show"}]"#
                } else if first_line.starts_with("GET /api/v3/episodefile?seriesId=42 ") {
                    r#"[{"id":900,"path":"/media/tv/Show/S01E01E02.mkv","relativePath":"S01E01E02.mkv"}]"#
                } else if first_line.starts_with("POST /api/v3/command ") {
                    r#"{"id":1,"status":"queued"}"#
                } else if first_line.starts_with("GET /api/v3/episode?seriesId=42 ") {
                    r#"[{"id":101,"episodeFileId":900},{"id":102,"episodeFileId":900},{"id":103,"episodeFileId":901}]"#
                } else if first_line.starts_with("PUT /api/v3/episode/monitor ") {
                    r#"[{"id":101,"monitored":false},{"id":102,"monitored":false}]"#
                } else {
                    "{}"
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let res = notify_radarr_or_sonarr(&ArrNotifyConfig {
            arr: "sonarr".into(),
            host: format!("http://{addr}"),
            api_key: "sonarr-test-key".into(),
            file_path: "/media/tv/Show/S01E01E02.mkv".into(),
            refresh: true,
            unmonitor: true,
        })
        .await
        .unwrap();
        srv.await.unwrap();

        assert!(res.matched);
        assert_eq!(res.refreshed_ids, vec![42]);
        assert_eq!(res.unmonitored_ids, vec![101, 102]);
        let reqs = seen.lock().unwrap();
        let monitor_req = reqs
            .iter()
            .find(|(line, _)| line.starts_with("PUT /api/v3/episode/monitor"))
            .expect("expected monitor PUT");
        let parsed: Value = serde_json::from_str(&monitor_req.1).unwrap();
        assert_eq!(parsed["episodeIds"], json!([101, 102]));
        assert_eq!(parsed["monitored"], json!(false));
    }

    #[tokio::test]
    async fn add_movie_to_radarr_creates_new_record() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let created_payload = Arc::new(Mutex::new(None::<Value>));
        let created_srv = created_payload.clone();

        let srv = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (first_line, _, body) = read_http_request(&mut sock).await;
                let resp_body = if first_line.starts_with("GET /api/v3/movie/lookup") {
                    r#"[{"title":"Arrival","tmdbId":329865,"year":2016}]"#
                } else if first_line.starts_with("GET /api/v3/movie ") {
                    r#"[]"#
                } else if first_line.starts_with("POST /api/v3/movie ") {
                    let parsed: Value = serde_json::from_slice(&body).unwrap();
                    *created_srv.lock().unwrap() = Some(parsed);
                    r#"{"id":77,"title":"Arrival","tmdbId":329865}"#
                } else {
                    "{}"
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let out = add_movie_to_radarr(&RadarrAddMovieConfig {
            host: format!("http://{addr}"),
            api_key: "radarr-key".into(),
            term: "Arrival".into(),
            root_folder_path: "/movies".into(),
            quality_profile_id: 4,
            monitored: true,
            search_for_movie: false,
        })
        .await
        .unwrap();
        srv.await.unwrap();

        assert!(out.created);
        assert_eq!(out.movie_id, Some(77));
        assert_eq!(out.tmdb_id, Some(329865));
        let body = created_payload.lock().unwrap().clone().unwrap();
        assert_eq!(body["rootFolderPath"], "/movies");
        assert_eq!(body["qualityProfileId"], 4);
    }

    #[tokio::test]
    async fn plex_refresh_translates_storage_prefix() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<String>();

        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (first_line, _, _) = read_http_request(&mut sock).await;
            let _ = tx.send(first_line);
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
        });

        let out = send_plex_refresh(&PlexRefreshConfig {
            base_url: format!("http://{addr}"),
            token: "plex-tok".into(),
            section_id: "3".into(),
            file_path: Some("/mnt/nas/movies/Dune/Dune.mkv".into()),
            source_prefix: "/mnt/nas".into(),
            target_prefix: "/data".into(),
        })
        .await
        .unwrap();
        let first_line = rx.await.unwrap();
        srv.await.unwrap();

        assert_eq!(out.translated_path.as_deref(), Some("/data/movies/Dune"));
        assert!(first_line.contains("/library/sections/3/refresh?path=%2Fdata%2Fmovies%2FDune"));
    }

    #[tokio::test]
    async fn autoscan_and_apprise_deliver_to_mock_endpoints() {
        // 1. Authenticated Autoscan
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<(String, String)>();
        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (first_line, hdrs, _) = read_http_request(&mut sock).await;
            let _ = tx.send((first_line, hdrs));
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await;
        });

        let out = send_autoscan_notification(&AutoscanConfig {
            base_url: format!("http://{addr}"),
            mode: "autoscan".into(),
            username: "admin".into(),
            secret: "s3cr3t".into(),
            file_path: "/srv/media/TV/Ep1.mkv".into(),
            source_prefix: "/srv/media".into(),
            target_prefix: "/media".into(),
        })
        .await
        .unwrap();
        let (line, hdrs) = rx.await.unwrap();
        srv.await.unwrap();
        assert_eq!(out.translated_path, "/media/TV");
        assert!(line.contains("POST /triggers/manual?dir=%2Fmedia%2FTV"));
        assert!(hdrs.to_ascii_lowercase().contains("authorization: basic "));

        // 2. Apprise HTTP adapter
        let listener2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let (tx2, rx2) = tokio::sync::oneshot::channel::<Vec<u8>>();
        let srv2 = tokio::spawn(async move {
            let (mut sock, _) = listener2.accept().await.unwrap();
            let (_, _, body) = read_http_request(&mut sock).await;
            let _ = tx2.send(body);
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await;
        });
        let a_out = send_apprise_notification(&AppriseConfig {
            apprise_api_url: Some(format!("http://{addr2}/notify")),
            urls: "json://localhost/test".into(),
            title: "Helm Alert".into(),
            body: "Clip transcoded".into(),
            notify_type: "success".into(),
            auth_header: None,
        })
        .await
        .unwrap();
        let abody = rx2.await.unwrap();
        srv2.await.unwrap();
        assert_eq!(a_out.transport, "http");
        let parsed: Value = serde_json::from_slice(&abody).unwrap();
        assert_eq!(parsed["title"], "Helm Alert");
        assert_eq!(parsed["body"], "Clip transcoded");
        assert_eq!(parsed["urls"], "json://localhost/test");
    }
}
