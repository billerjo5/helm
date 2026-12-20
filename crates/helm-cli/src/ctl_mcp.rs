use std::collections::HashSet;
use std::io::Write;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use clap::Subcommand;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::ctl::{CtlOutput, HelmCtlClient};

#[derive(Subcommand, Debug, Clone)]
pub enum McpCmd {
    /// Discover MCP tools currently permitted by the server
    Tools {
        /// Optional client-side category filter (comma-separated: read,write,destructive,raw_api)
        #[arg(long)]
        allow: Option<String>,
    },
    /// Call a permitted MCP tool by name
    Call {
        /// MCP tool name (e.g. helm_list_jobs, helm_dashboard_summary)
        tool: String,
        /// Optional JSON object of tool arguments (default: {})
        #[arg(long, default_value = "{}")]
        args: String,
        /// Optional client-side category allowlist (comma-separated: read,write,destructive,raw_api)
        #[arg(long)]
        allow: Option<String>,
        /// Optional per-call timeout in seconds
        #[arg(long)]
        call_timeout: Option<u64>,
    },
    /// Read or update server MCP settings and inspect environment locks
    Settings {
        /// Enable the server MCP endpoint
        #[arg(long)]
        enable: bool,
        /// Disable the server MCP endpoint
        #[arg(long)]
        disable: bool,
        /// Permit read-only MCP tools
        #[arg(long)]
        allow_read: Option<bool>,
        /// Permit non-destructive write MCP tools
        #[arg(long)]
        allow_write: Option<bool>,
        /// Permit destructive MCP tools
        #[arg(long)]
        allow_destructive: Option<bool>,
        /// Expose unredacted Flow variable values via MCP
        #[arg(long)]
        allow_variables: Option<bool>,
        /// Permit raw database/diagnostics MCP tools
        #[arg(long)]
        allow_raw_api: Option<bool>,
    },
    /// Run a local MCP stdio JSON-RPC 2.0 bridge forwarding requests to the Helm server
    Stdio {
        /// Optional client-side category allowlist (comma-separated: read,write,destructive,raw_api)
        #[arg(long)]
        allow: Option<String>,
        /// Optional per-call timeout in seconds
        #[arg(long)]
        call_timeout: Option<u64>,
        /// Print a client-specific MCP setup snippet instead of starting stdio (claude-desktop, cursor, codex, t3-code, generic)
        #[arg(long)]
        print_config: Option<String>,
    },
    /// Generate a ready-to-paste client MCP configuration snippet
    ConfigSnippet {
        /// Target client: claude-desktop, cursor, codex, t3-code, or generic
        #[arg(long, default_value = "claude-desktop")]
        client: String,
        /// Transport mode: cli (local stdio bridge) or url (direct HTTP MCP endpoint)
        #[arg(long, default_value = "cli")]
        transport: String,
        /// Optional API key or HELM_MCP_TOKEN placeholder to embed in snippet
        #[arg(long)]
        key_placeholder: Option<String>,
        /// Optional --allow filter to embed in CLI transport snippet
        #[arg(long)]
        allow: Option<String>,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum ServersCmd {
    /// List configured remote Helm servers (credentials masked)
    List,
    /// Register a remote Helm server for multi-server monitoring
    Add {
        /// Friendly server label
        name: String,
        /// Remote Helm server base URL (e.g. http://192.168.1.50:8484)
        url: String,
        /// Optional read-scoped API key for the remote server
        #[arg(long)]
        remote_api_key: Option<String>,
        /// Register the remote server in disabled state
        #[arg(long)]
        disabled: bool,
    },
    /// Remove a configured remote Helm server by ID
    Remove { id: String },
    /// Aggregate live status, version, nodes, active jobs, and queues across local + remote servers
    Summary,
}

fn parse_allow_filter(raw: Option<&str>) -> Result<Option<HashSet<String>>> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let mut set = HashSet::new();
    for part in raw.split([',', ' ']).filter(|s| !s.is_empty()) {
        match part.trim().to_ascii_lowercase().as_str() {
            "read" => {
                set.insert("read".to_string());
            }
            "write" => {
                set.insert("write".to_string());
            }
            "destructive" | "delete" => {
                set.insert("destructive".to_string());
            }
            "raw" | "raw_api" | "rawapi" | "db" => {
                set.insert("raw_api".to_string());
            }
            "all" | "*" => {
                set.insert("read".to_string());
                set.insert("write".to_string());
                set.insert("destructive".to_string());
                set.insert("raw_api".to_string());
            }
            other => {
                return Err(anyhow!(
                    "Unknown --allow category '{other}' (expected read, write, destructive, raw_api, or all)"
                ));
            }
        }
    }
    Ok(Some(set))
}

fn tool_allowed(tool: &Value, allowed: &HashSet<String>) -> bool {
    tool["annotations"]["category"]
        .as_str()
        .is_some_and(|category| allowed.contains(category))
}

async fn enforce_tool_allowlist(
    client: &HelmCtlClient,
    name: &str,
    arguments: &Value,
    allowed: &HashSet<String>,
    call_timeout: Option<u64>,
) -> Result<()> {
    if name == "helm_scan_library"
        && arguments["fresh"].as_bool() == Some(true)
        && !allowed.contains("destructive")
    {
        anyhow::bail!(
            "A fresh scan is blocked by local --allow filter without destructive permission"
        );
    }
    let list = send_mcp_rpc(
        client,
        json!({"jsonrpc": "2.0", "id": 0, "method": "tools/list"}),
        call_timeout,
    )
    .await?;
    let tools = list["result"]["tools"]
        .as_array()
        .context("Server did not provide an MCP tool list")?;
    if tools
        .iter()
        .any(|tool| tool["name"].as_str() == Some(name) && tool_allowed(tool, allowed))
    {
        Ok(())
    } else {
        Err(anyhow!("Tool '{name}' is blocked by local --allow filter"))
    }
}

pub fn build_mcp_config_snippet(
    server_url: &str,
    client: &str,
    transport: &str,
    key_placeholder: Option<&str>,
    allow: Option<&str>,
) -> Result<Value> {
    let filter = parse_allow_filter(allow)?;
    let url = crate::ctl_config::parse_server_url(server_url)?;
    let base = url.as_str().trim_end_matches('/');
    let mcp_url = format!("{base}/api/v1/mcp");
    let key = key_placeholder
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("<YOUR_HELM_API_KEY_OR_MCP_TOKEN>");

    let transport_norm = transport.trim().to_ascii_lowercase();
    let client_norm = client.trim().to_ascii_lowercase();

    let server_entry = match transport_norm.as_str() {
        "url" | "http" => {
            if filter.is_some() {
                anyhow::bail!("--allow requires CLI transport");
            }
            json!({
                "type": "http",
                "url": mcp_url,
                "headers": {
                    "X-API-Key": key
                }
            })
        }

        "cli" | "stdio" => {
            let mut args = vec![
                "ctl".to_string(),
                "--server".to_string(),
                base.to_string(),
                "mcp".to_string(),
                "stdio".to_string(),
            ];
            if let Some(a) = allow.map(str::trim).filter(|s| !s.is_empty()) {
                args.push("--allow".to_string());
                args.push(a.to_string());
            }
            json!({
                "command": "helm",
                "args": args,
                "env": {
                    "HELM_API_KEY": key
                }
            })
        }
        other => {
            return Err(anyhow!(
                "Unsupported transport '{other}' (expected 'cli' or 'url')"
            ));
        }
    };

    let (label, target_file, config) = match client_norm.as_str() {
        "claude-desktop" | "claude" => (
            "Claude Desktop",
            "claude_desktop_config.json",
            json!({ "mcpServers": { "helm": server_entry } }),
        ),
        "cursor" => (
            "Cursor",
            ".cursor/mcp.json",
            json!({ "mcpServers": { "helm": server_entry } }),
        ),
        "codex" => {
            let mut toml = String::from("[mcp_servers.helm]\n");
            if let Some(url) = server_entry.get("url") {
                toml.push_str(&format!(
                    "url = {url}\n\n[mcp_servers.helm.http_headers]\nX-API-Key = {}",
                    server_entry["headers"]["X-API-Key"]
                ));
            } else {
                toml.push_str(&format!(
                    "command = {}\nargs = {}\n\n[mcp_servers.helm.env]\nHELM_API_KEY = {}",
                    server_entry["command"],
                    server_entry["args"],
                    server_entry["env"]["HELM_API_KEY"]
                ));
            }
            ("Codex", "~/.codex/config.toml", Value::String(toml))
        }
        "t3-code" | "t3" => (
            "T3 Code",
            "MCP JSON settings",
            json!({ "mcpServers": { "helm": server_entry } }),
        ),
        "generic" | "json" => (
            "Generic MCP Client",
            "mcp.json",
            json!({ "mcpServers": { "helm": server_entry } }),
        ),
        other => {
            return Err(anyhow!(
                "Unsupported client '{other}' (expected claude-desktop, cursor, codex, t3-code, or generic)"
            ));
        }
    };

    Ok(json!({
        "client": client_norm,
        "clientLabel": label,
        "transport": transport_norm,
        "targetFile": target_file,
        "endpoint": mcp_url,
        "config": config,
    }))
}

async fn send_mcp_rpc(
    client: &HelmCtlClient,
    payload: Value,
    timeout_override: Option<u64>,
) -> Result<Value> {
    let (status, val) = client
        .request_json_status_with_timeout(
            reqwest::Method::POST,
            &["api", "v1", "mcp"],
            &[],
            Some(payload),
            timeout_override.map(|secs| Duration::from_secs(secs.max(1))),
        )
        .await?;
    if !status.is_success() {
        anyhow::bail!("MCP server returned HTTP {status}");
    }
    Ok(val)
}

pub async fn dispatch_mcp(client: &HelmCtlClient, cmd: McpCmd) -> Result<CtlOutput> {
    match cmd {
        McpCmd::Tools { allow } => {
            let allow_set = parse_allow_filter(allow.as_deref())?;
            let resp = send_mcp_rpc(
                client,
                json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} }),
                None,
            )
            .await?;
            if let Some(err) = resp.get("error").filter(|v| !v.is_null()) {
                return Err(anyhow!(
                    "MCP tools/list failed: {}",
                    err["message"].as_str().unwrap_or("unknown error")
                ));
            }
            let mut tools = resp["result"]["tools"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if let Some(allowed) = &allow_set {
                tools.retain(|tool| tool_allowed(tool, allowed));
            }
            let lines = if tools.is_empty() {
                "No MCP tools available for current permissions.".to_string()
            } else {
                tools
                    .iter()
                    .map(|t| {
                        format!(
                            "{:<24} [{:<11}] {}",
                            t["name"].as_str().unwrap_or("?"),
                            t["annotations"]["category"].as_str().unwrap_or("?"),
                            t["description"].as_str().unwrap_or("")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok(CtlOutput {
                json: json!({ "count": tools.len(), "tools": tools }),
                human: lines,
            })
        }
        McpCmd::Call {
            tool,
            args,
            allow,
            call_timeout,
        } => {
            let allow_set = parse_allow_filter(allow.as_deref())?;
            let parsed_args: Value =
                serde_json::from_str(&args).context("Invalid JSON for --args")?;
            if !parsed_args.is_object() {
                anyhow::bail!("--args must be a JSON object");
            }
            let tool = tool.trim();
            if let Some(allowed) = &allow_set {
                enforce_tool_allowlist(client, tool, &parsed_args, allowed, call_timeout).await?;
            }
            let resp = send_mcp_rpc(
                client,
                json!({
                    "jsonrpc": "2.0",
                    "id": 2,
                    "method": "tools/call",
                    "params": {
                        "name": tool,
                        "arguments": parsed_args
                    }
                }),
                call_timeout,
            )
            .await?;
            if let Some(err) = resp.get("error").filter(|v| !v.is_null()) {
                return Err(anyhow!(
                    "MCP tools/call '{}' failed: {}",
                    tool,
                    err["message"].as_str().unwrap_or("unknown error")
                ));
            }
            let result = resp["result"].clone();
            let human = result["content"]
                .as_array()
                .and_then(|a| a.first())
                .and_then(|c| c["text"].as_str())
                .map(str::to_string)
                .unwrap_or_else(|| serde_json::to_string_pretty(&result).unwrap_or_default());
            if result["isError"].as_bool() == Some(true) {
                anyhow::bail!("MCP tool failed: {human}");
            }
            Ok(CtlOutput {
                json: result,
                human,
            })
        }
        McpCmd::Settings {
            enable,
            disable,
            allow_read,
            allow_write,
            allow_destructive,
            allow_variables,
            allow_raw_api,
        } => {
            if enable && disable {
                return Err(anyhow!("Cannot pass both --enable and --disable"));
            }
            let mut body = serde_json::Map::new();
            if enable {
                body.insert("enabled".into(), json!(true));
            } else if disable {
                body.insert("enabled".into(), json!(false));
            }
            if let Some(v) = allow_read {
                body.insert("allowRead".into(), json!(v));
            }
            if let Some(v) = allow_write {
                body.insert("allowWrite".into(), json!(v));
            }
            if let Some(v) = allow_destructive {
                body.insert("allowDestructive".into(), json!(v));
            }
            if let Some(v) = allow_variables {
                body.insert("allowVariables".into(), json!(v));
            }
            if let Some(v) = allow_raw_api {
                body.insert("allowRawApi".into(), json!(v));
            }
            let res = if body.is_empty() {
                client
                    .request_json(
                        reqwest::Method::GET,
                        &["api", "v1", "mcp", "settings"],
                        &[],
                        None,
                    )
                    .await?
            } else {
                client
                    .request_json(
                        reqwest::Method::PUT,
                        &["api", "v1", "mcp", "settings"],
                        &[],
                        Some(Value::Object(body)),
                    )
                    .await?
            };
            let human = format!(
                "MCP Server : {} (env-locked: {})\nPermissions: read={} write={} destructive={} variables={} rawApi={} (env-locked: {})\nTools      : {} available\nEndpoint   : {}",
                if res["enabled"].as_bool().unwrap_or(false) { "enabled" } else { "disabled" },
                res["locks"]["enabled"].as_bool().unwrap_or(false),
                res["allowRead"].as_bool().unwrap_or(false),
                res["allowWrite"].as_bool().unwrap_or(false),
                res["allowDestructive"].as_bool().unwrap_or(false),
                res["allowVariables"].as_bool().unwrap_or(false),
                res["allowRawApi"].as_bool().unwrap_or(false),
                res["locks"]["permissions"].as_bool().unwrap_or(false),
                res["toolCount"].as_u64().unwrap_or(0),
                res["endpoint"].as_str().unwrap_or("/api/v1/mcp"),
            );
            Ok(CtlOutput { json: res, human })
        }
        McpCmd::ConfigSnippet {
            client: target_client,
            transport,
            key_placeholder,
            allow,
        } => {
            let snippet = build_mcp_config_snippet(
                client.base_url().as_str(),
                &target_client,
                &transport,
                key_placeholder.as_deref(),
                allow.as_deref(),
            )?;
            let human = format!(
                "# {} ({} transport) — {}\n{}",
                snippet["clientLabel"].as_str().unwrap_or(&target_client),
                snippet["transport"].as_str().unwrap_or(&transport),
                snippet["targetFile"].as_str().unwrap_or("mcp.json"),
                snippet["config"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(
                        || serde_json::to_string_pretty(&snippet["config"]).unwrap_or_default()
                    )
            );
            Ok(CtlOutput {
                json: snippet,
                human,
            })
        }
        McpCmd::Stdio {
            allow,
            call_timeout,
            print_config,
        } => {
            if let Some(target_client) = print_config {
                let snippet = build_mcp_config_snippet(
                    client.base_url().as_str(),
                    &target_client,
                    "cli",
                    None,
                    allow.as_deref(),
                )?;
                let human = snippet["config"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        serde_json::to_string_pretty(&snippet["config"]).unwrap_or_default()
                    });
                return Ok(CtlOutput {
                    json: snippet,
                    human,
                });
            }
            run_mcp_stdio_bridge(client, allow.as_deref(), call_timeout).await?;
            Ok(CtlOutput {
                json: Value::Null,
                human: String::new(),
            })
        }
    }
}

async fn run_mcp_stdio_bridge(
    client: &HelmCtlClient,
    allow: Option<&str>,
    call_timeout: Option<u64>,
) -> Result<()> {
    let allow_set = parse_allow_filter(allow)?;
    let stdin = tokio::io::stdin();
    let mut reader = BufReader::new(stdin).lines();
    let stdout = std::io::stdout();

    while let Some(line) = reader.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {e}") }
                });
                let mut out = stdout.lock();
                writeln!(out, "{}", err_resp)?;
                out.flush()?;
                continue;
            }
        };
        let method = req["method"].as_str();
        let is_valid = req["jsonrpc"].as_str() == Some("2.0") && method.is_some();
        let is_notification = is_valid && req.get("id").is_none();
        let violation = if method == Some("tools/call") {
            if let Some(allowed) = &allow_set {
                let name = req["params"]["name"].as_str().unwrap_or("").trim();
                enforce_tool_allowlist(
                    client,
                    name,
                    &req["params"]["arguments"],
                    allowed,
                    call_timeout,
                )
                .await
                .err()
            } else {
                None
            }
        } else {
            None
        };
        let mut resp = if !is_valid {
            json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": -32600, "message": "Invalid JSON-RPC request" }
            })
        } else if let Some(error) = violation {
            json!({
                "jsonrpc": "2.0",
                "id": req["id"],
                "error": { "code": -32003, "message": error.to_string() }
            })
        } else {
            match send_mcp_rpc(client, req.clone(), call_timeout).await {
                Ok(v) => v,
                Err(e) => json!({
                    "jsonrpc": "2.0",
                    "id": req["id"],
                    "error": { "code": -32000, "message": format!("Upstream MCP transport error: {e}") }
                }),
            }
        };

        // Filter tools/list results by --allow if requested
        if method == Some("tools/list") {
            if let Some(allowed) = &allow_set {
                if let Some(arr) = resp
                    .get_mut("result")
                    .and_then(|r| r.get_mut("tools"))
                    .and_then(|t| t.as_array_mut())
                {
                    arr.retain(|tool| tool_allowed(tool, allowed));
                }
            }
        }

        if !is_notification {
            let mut out = stdout.lock();
            writeln!(out, "{}", resp)?;
            out.flush()?;
        }
    }
    Ok(())
}

pub async fn dispatch_servers(client: &HelmCtlClient, cmd: ServersCmd) -> Result<CtlOutput> {
    match cmd {
        ServersCmd::List => {
            let res = client
                .request_json(reqwest::Method::GET, &["api", "v1", "servers"], &[], None)
                .await?;
            let list = res.as_array().cloned().unwrap_or_default();
            let human = if list.is_empty() {
                "No remote Helm servers configured.".to_string()
            } else {
                list.iter()
                    .map(|s| {
                        format!(
                            "{}  {:<20}  {}  key={}  {}",
                            s["id"].as_str().unwrap_or("?"),
                            s["name"].as_str().unwrap_or("?"),
                            s["url"].as_str().unwrap_or("?"),
                            s["apiKeyPreview"].as_str().unwrap_or("none"),
                            if s["enabled"].as_bool().unwrap_or(true) {
                                "enabled"
                            } else {
                                "disabled"
                            }
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok(CtlOutput { json: res, human })
        }
        ServersCmd::Add {
            name,
            url,
            remote_api_key,
            disabled,
        } => {
            let res = client
                .request_json(
                    reqwest::Method::POST,
                    &["api", "v1", "servers"],
                    &[],
                    Some(json!({
                        "name": name,
                        "url": url,
                        "apiKey": remote_api_key,
                        "enabled": !disabled,
                    })),
                )
                .await?;
            let human = format!(
                "Added remote server '{}' ({}) id={}",
                res["name"].as_str().unwrap_or(&name),
                res["url"].as_str().unwrap_or(&url),
                res["id"].as_str().unwrap_or("?")
            );
            Ok(CtlOutput { json: res, human })
        }
        ServersCmd::Remove { id } => {
            let res = client
                .request_json(
                    reqwest::Method::DELETE,
                    &["api", "v1", "servers", id.as_str()],
                    &[],
                    None,
                )
                .await?;
            Ok(CtlOutput {
                json: res,
                human: format!("Removed remote server {id}."),
            })
        }
        ServersCmd::Summary => {
            let res = client
                .request_json(
                    reqwest::Method::GET,
                    &["api", "v1", "servers", "summary"],
                    &[],
                    None,
                )
                .await?;
            let totals = &res["totals"];
            let mut lines = vec![format!(
                "Fleet: {}/{} online · files={} queued={} processing={} activeJobs={} nodes={}/{}",
                totals["onlineServers"].as_u64().unwrap_or(0),
                totals["serverCount"].as_u64().unwrap_or(0),
                totals["totalFiles"].as_i64().unwrap_or(0),
                totals["queuedTranscode"].as_i64().unwrap_or(0),
                totals["processing"].as_i64().unwrap_or(0),
                totals["activeJobs"].as_u64().unwrap_or(0),
                totals["onlineNodes"].as_u64().unwrap_or(0),
                totals["totalNodes"].as_u64().unwrap_or(0),
            )];
            if let Some(srvs) = res["servers"].as_array() {
                for s in srvs {
                    let status = if s["reachable"].as_bool().unwrap_or(false) {
                        format!("online v{}", s["version"].as_str().unwrap_or("?"))
                    } else {
                        format!("offline ({})", s["error"].as_str().unwrap_or("unreachable"))
                    };
                    lines.push(format!(
                        "  - {} [{}]: {} · files={} queued={} activeJobs={} nodes={}/{}",
                        s["name"].as_str().unwrap_or("?"),
                        if s["isLocal"].as_bool().unwrap_or(false) {
                            "local"
                        } else {
                            s["url"].as_str().unwrap_or("remote")
                        },
                        status,
                        s["totalFiles"].as_i64().unwrap_or(0),
                        s["queuedTranscode"].as_i64().unwrap_or(0),
                        s["activeJobs"].as_u64().unwrap_or(0),
                        s["onlineNodes"].as_u64().unwrap_or(0),
                        s["totalNodes"].as_u64().unwrap_or(0),
                    ));
                }
            }
            Ok(CtlOutput {
                json: res,
                human: lines.join("\n"),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_snippets_differ_by_client_and_transport() {
        let claude_cli = build_mcp_config_snippet(
            "http://127.0.0.1:8484",
            "claude-desktop",
            "cli",
            Some("hlm_key_demo"),
            Some("read"),
        )
        .unwrap();
        let cursor_url = build_mcp_config_snippet(
            "http://127.0.0.1:8484",
            "cursor",
            "url",
            Some("hlm_key_demo"),
            None,
        )
        .unwrap();
        let codex_cli =
            build_mcp_config_snippet("http://127.0.0.1:8484", "codex", "cli", None, None).unwrap();

        assert_eq!(claude_cli["targetFile"], "claude_desktop_config.json");
        assert_eq!(
            claude_cli["config"]["mcpServers"]["helm"]["command"],
            "helm"
        );
        let args = claude_cli["config"]["mcpServers"]["helm"]["args"]
            .as_array()
            .unwrap();
        assert!(args.iter().any(|a| a == "stdio"));
        assert!(args.iter().any(|a| a == "--allow"));

        assert_eq!(cursor_url["targetFile"], ".cursor/mcp.json");
        assert_eq!(
            cursor_url["config"]["mcpServers"]["helm"]["url"],
            "http://127.0.0.1:8484/api/v1/mcp"
        );
        assert_eq!(
            cursor_url["config"]["mcpServers"]["helm"]["headers"]["X-API-Key"],
            "hlm_key_demo"
        );
        assert_eq!(codex_cli["clientLabel"], "Codex");
        assert!(codex_cli["config"]
            .as_str()
            .unwrap()
            .starts_with("[mcp_servers.helm]"));
        assert!(codex_cli["config"]
            .as_str()
            .unwrap()
            .contains("HELM_API_KEY ="));
    }

    #[tokio::test]
    async fn allowlist_blocks_tools_without_a_discovered_category() {
        let handler = |axum::Json(rpc): axum::Json<Value>| async move {
            assert_eq!(rpc["method"], "tools/list");
            axum::Json(json!({"result": {"tools": [
                {"name": "unknown_category"},
                {"name": "restricted", "annotations": {"category": "write"}}
            ]}}))
        };
        let app = axum::Router::new().route("/api/v1/mcp", axum::routing::post(handler));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client =
            HelmCtlClient::new(&format!("http://{}", listener.local_addr().unwrap()), None)
                .unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        for name in ["missing", "unknown_category", "restricted"] {
            let error = dispatch_mcp(
                &client,
                McpCmd::Call {
                    tool: name.into(),
                    args: "{}".into(),
                    allow: Some("read".into()),
                    call_timeout: Some(1),
                },
            )
            .await
            .err()
            .expect("tool call should be blocked");
            assert!(error
                .to_string()
                .contains("blocked by local --allow filter"));
        }
        let error = dispatch_mcp(
            &client,
            McpCmd::Call {
                tool: "helm_scan_library".into(),
                args: r#"{"libraryId":"test","fresh":true}"#.into(),
                allow: Some("write".into()),
                call_timeout: Some(1),
            },
        )
        .await
        .err()
        .expect("a fresh scan should be blocked without destructive permission");
        assert!(error.to_string().contains("without destructive permission"));
        task.abort();
    }

    #[test]
    fn allow_filter_parses_aliases_and_rejects_unknown() {
        let set = parse_allow_filter(Some("read,raw")).unwrap().unwrap();
        assert!(set.contains("read"));
        assert!(set.contains("raw_api"));
        assert!(!set.contains("write"));
        assert!(parse_allow_filter(Some("bogus")).is_err());
    }
}
