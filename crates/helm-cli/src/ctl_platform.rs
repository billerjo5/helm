use anyhow::{anyhow, Context, Result};
use clap::{CommandFactory, Subcommand, ValueEnum};
use serde_json::{json, Value};

use crate::ctl::{CtlOutput, HelmCtlClient};

#[derive(Subcommand, Debug, Clone)]
pub enum NotifyCmd {
    /// Show configured notification channels and Discord alert rules
    Show,
    /// Configure or update Discord webhook alert rules
    Set {
        /// Discord webhook URL
        #[arg(long)]
        discord: Option<String>,
        /// Custom multi-line deployment context text sent with enabled alerts
        #[arg(long)]
        text: Option<String>,
        /// Enable the Discord integration
        #[arg(long)]
        enable: bool,
        /// Disable the Discord integration
        #[arg(long)]
        disable: bool,
        /// Event(s) to enable (repeatable, e.g. --on on_transcode_success --on on_staged)
        #[arg(long = "on")]
        on: Vec<String>,
        /// Event(s) to disable (repeatable)
        #[arg(long = "off")]
        off: Vec<String>,
    },
    /// Send a test notification to configured notification sink(s)
    Test {
        /// Optional event name to test (respects event subscriptions unless --force)
        #[arg(long)]
        event: Option<String>,
        /// Optional integration ID or display name
        #[arg(long)]
        integration: Option<String>,
        /// Optional custom message body
        #[arg(long)]
        message: Option<String>,
        /// Deliver even if the integration is not subscribed to --event
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum ServerCmd {
    /// Check dispatch readiness (server healthy + minimum eligible online worker nodes)
    Ready {
        /// Minimum number of online non-paused worker nodes required (default: 1)
        #[arg(long, default_value_t = 1)]
        nodes: usize,
    },
    /// Display server UTC/local clock, timezone, and schedule slot
    Time,
    /// Inspect SQLite database health and row counts by collection
    DbStatus,
    #[command(flatten)]
    Managed(crate::ctl_system::ServerCmd),
    /// Inspect Helm edition / license status (open-source: all features enabled)
    ProStatus {
        #[arg(long)]
        refresh: bool,
        #[arg(long)]
        check: bool,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum SettingsCmd {
    /// Get or set the console appearance theme (dark or light)
    Theme {
        /// Optional theme to set (dark or light); omit to read current value
        #[arg(value_parser = ["dark", "light"])]
        value: Option<String>,
    },
    /// Get or set the default interface language (en, es, fr, de, pt, it, nl, ja, zh)
    Language {
        #[arg(value_parser = ["en", "es", "fr", "de", "pt", "it", "nl", "ja", "zh"])]
        value: Option<String>,
    },

    /// Read effective global server settings
    Get {
        /// Comma-separated setting keys to return
        #[arg(long)]
        keys: Option<String>,
        /// Include full values for nested objects
        #[arg(long)]
        full: bool,
        /// Include all public settings
        #[arg(long)]
        all: bool,
    },
    /// Describe setting names, types, defaults, and allowed values
    Describe {
        /// Optional setting group filter (queue, backups, flows, security, system)
        #[arg(long)]
        group: Option<String>,
    },
    /// Update one global setting value
    Set {
        key: String,
        value: String,
        /// Bypass client-side schema warning for custom setting keys
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum ApiCmd {
    /// List available REST API operations from /api/v1/openapi.json
    List {
        /// Filter operations by OpenAPI tag
        #[arg(long)]
        tag: Option<String>,
        /// Include all metadata
        #[arg(long)]
        all: bool,
        /// Compact one-line format
        #[arg(long)]
        compact: bool,
    },
    /// Describe an API operation's parameters and request schema
    Describe {
        /// Path (e.g. /files/{id}/sample) or substring to match
        operation: String,
        /// Optional HTTP method filter (GET, POST, PUT, PATCH, DELETE)
        #[arg(long)]
        method: Option<String>,
        /// Print full JSON schema block
        #[arg(long)]
        schema: bool,
    },
    /// Invoke an API operation directly
    Call {
        /// API path (e.g. /api/v1/system/time or /system/time)
        path: String,
        /// HTTP method (default: GET, or POST when --data is provided)
        #[arg(long)]
        method: Option<String>,
        /// JSON request body string, or @path/to/file.json
        #[arg(long)]
        data: Option<String>,
        /// Prefer session token cookie over API key if both are configured
        #[arg(long)]
        use_token: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CompletionShell {
    Bash,
    Zsh,
    Fish,
    Powershell,
}

pub async fn run_notify(client: &HelmCtlClient, cmd: NotifyCmd) -> Result<CtlOutput> {
    match cmd {
        NotifyCmd::Show => {
            let res = client
                .request_json(
                    reqwest::Method::GET,
                    &["api", "v1", "notifications"],
                    &[],
                    None,
                )
                .await?;
            let mut lines = Vec::new();
            if let Some(d) = res.get("discord").filter(|v| !v.is_null()) {
                let events = d["events"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                lines.push(format!(
                    "Discord: {} ({}) · URL: {}",
                    d["name"].as_str().unwrap_or("Discord"),
                    if d["enabled"].as_bool().unwrap_or(false) {
                        "enabled"
                    } else {
                        "disabled"
                    },
                    d["urlMasked"].as_str().unwrap_or("-")
                ));
                if let Some(ct) = d["customText"].as_str().filter(|s| !s.is_empty()) {
                    lines.push(format!("Context: {}", ct.replace('\n', " | ")));
                }
                lines.push(format!(
                    "Events : {}",
                    if events.is_empty() { "(none)" } else { &events }
                ));
            } else {
                lines.push("Discord: not configured".into());
            }
            let count = res["integrations"]
                .as_array()
                .map(|a| a.len())
                .unwrap_or(0);
            lines.push(format!("Notification integrations: {count}"));
            Ok(CtlOutput {
                json: res,
                human: lines.join("\n"),
            })
        }
        NotifyCmd::Set {
            discord,
            text,
            enable,
            disable,
            on,
            off,
        } => {
            if enable && disable {
                return Err(anyhow!("Cannot pass both --enable and --disable"));
            }
            let mut body = serde_json::Map::new();
            if let Some(url) = discord {
                body.insert("webhookUrl".into(), json!(url));
            }
            if let Some(ct) = text {
                body.insert("customText".into(), json!(ct));
            }
            if enable {
                body.insert("enabled".into(), json!(true));
            } else if disable {
                body.insert("enabled".into(), json!(false));
            }
            if !on.is_empty() {
                body.insert("enableEvents".into(), json!(on));
            }
            if !off.is_empty() {
                body.insert("disableEvents".into(), json!(off));
            }
            let res = client
                .request_json(
                    reqwest::Method::PUT,
                    &["api", "v1", "notifications", "discord"],
                    &[],
                    Some(Value::Object(body)),
                )
                .await?;
            let ev_count = res["events"].as_array().map(|a| a.len()).unwrap_or(0);
            Ok(CtlOutput {
                json: res.clone(),
                human: format!(
                    "Updated Discord notification rule ({}) with {} event(s)",
                    res["urlMasked"].as_str().unwrap_or("-"),
                    ev_count
                ),
            })
        }
        NotifyCmd::Test {
            event,
            integration,
            message,
            force,
        } => {
            let res = client
                .request_json(
                    reqwest::Method::POST,
                    &["api", "v1", "notifications", "test"],
                    &[],
                    Some(json!({
                        "event": event,
                        "integration": integration,
                        "message": message,
                        "force": force,
                    })),
                )
                .await?;
            let delivered = res["delivered"].as_u64().unwrap_or(0);
            let skipped = res["skipped"].as_u64().unwrap_or(0);
            let failed = res["failed"].as_u64().unwrap_or(0);
            let ev = res["event"].as_str().unwrap_or("test").to_string();
            Ok(CtlOutput {
                json: res,
                human: format!(
                    "Notification test ({ev}): {delivered} delivered, {skipped} skipped, {failed} failed"
                ),
            })
        }
    }
}

pub async fn run_server(client: &HelmCtlClient, cmd: ServerCmd) -> Result<CtlOutput> {
    match cmd {
        ServerCmd::Ready { nodes: min_nodes } => {
            let health = client
                .request_json(reqwest::Method::GET, &["health"], &[], None)
                .await?;
            let nodes_val = client
                .request_json(reqwest::Method::GET, &["api", "v1", "nodes"], &[], None)
                .await?;
            let nodes_arr = nodes_val.as_array().cloned().unwrap_or_default();
            let eligible: Vec<&Value> = nodes_arr
                .iter()
                .filter(|n| {
                    (n["status"].as_str() == Some("online")
                        || n["online"].as_bool().unwrap_or(false))
                        && !n["paused"].as_bool().unwrap_or(false)
                })
                .collect();
            let server_ok = health["ok"].as_bool().unwrap_or(false)
                || health["status"].as_str() == Some("ok");
            let ready = server_ok && eligible.len() >= min_nodes;
            let payload = json!({
                "ready": ready,
                "serverHealthy": server_ok,
                "version": health["version"],
                "eligibleNodes": eligible.len(),
                "totalNodes": nodes_arr.len(),
                "requiredNodes": min_nodes,
            });
            let human = format!(
                "Dispatch ready: {} (eligible nodes: {}/{}, required: {})",
                if ready { "YES" } else { "NO" },
                eligible.len(),
                nodes_arr.len(),
                min_nodes
            );
            if !ready {
                return Err(anyhow!(
                    "Server not dispatch-ready: {} eligible node(s) online, required {}",
                    eligible.len(),
                    min_nodes
                ));
            }
            Ok(CtlOutput {
                json: payload,
                human,
            })
        }
        ServerCmd::Time => {
            let res = client
                .request_json(
                    reqwest::Method::GET,
                    &["api", "v1", "system", "time"],
                    &[],
                    None,
                )
                .await?;
            let human = format!(
                "UTC: {} · Local: {} ({}) · Slot: {}",
                res["utc"].as_str().unwrap_or("-"),
                res["local"].as_str().unwrap_or("-"),
                res["timezone"].as_str().unwrap_or("-"),
                res["scheduleSlot"]
            );
            Ok(CtlOutput { json: res, human })
        }
        ServerCmd::DbStatus => {
            let res = client
                .request_json(
                    reqwest::Method::GET,
                    &["api", "v1", "system", "db-status"],
                    &[],
                    None,
                )
                .await?;
            let mut lines = vec![format!(
                "SQLite ({}) · {} bytes · {} migrations",
                res["journalMode"].as_str().unwrap_or("-"),
                res["dbSizeBytes"],
                res["migrationsApplied"]
            )];
            if let Some(cols) = res["collections"].as_array() {
                for c in cols {
                    lines.push(format!(
                        "  {:<20} {:>6} rows  ready={}",
                        c["collection"].as_str().unwrap_or("-"),
                        c["count"],
                        c["ready"]
                    ));
                }
            }
            Ok(CtlOutput {
                json: res,
                human: lines.join("\n"),
            })
        }
        ServerCmd::Managed(cmd) => crate::ctl_system::execute_server(client, cmd).await,
        ServerCmd::ProStatus { refresh, check } => {
            let health = client
                .request_json(reqwest::Method::GET, &["health"], &[], None)
                .await?;
            let res = json!({
                "edition": "open-source",
                "licenseRequired": false,
                "allFeaturesEnabled": true,
                "refreshed": refresh,
                "checked": check,
                "serverVersion": health["version"],
                "status": "active",
            });
            Ok(CtlOutput {
                json: res,
                human: format!(
                    "Helm v{} · Open-Source Edition (all features unlocked, no subscription required)",
                    health["version"].as_str().unwrap_or("unknown")
                ),
            })
        }
    }
}

pub async fn run_settings(client: &HelmCtlClient, cmd: SettingsCmd) -> Result<CtlOutput> {
    match cmd {
            SettingsCmd::Theme { value } => {
                if let Some(theme) = value {
                    let updated = client
                        .request_json(
                            reqwest::Method::PUT,
                            &["api", "v1", "system", "settings"],
                            &[],
                            Some(json!({ "ui_theme": theme })),
                        )
                        .await?;
                    let chosen = updated["ui_theme"].as_str().unwrap_or(&theme).to_string();
                    Ok(CtlOutput {
                        json: json!({ "theme": chosen }),
                        human: format!("Theme: {chosen}"),
                    })
                } else {
                    let settings = client
                        .request_json(
                            reqwest::Method::GET,
                            &["api", "v1", "system", "settings"],
                            &[],
                            None,
                        )
                        .await?;
                    let chosen = settings["ui_theme"].as_str().unwrap_or("dark").to_string();
                    Ok(CtlOutput {
                        json: json!({ "theme": chosen }),
                        human: format!("Theme: {chosen}"),
                    })
                }
            }
            SettingsCmd::Language { value } => {
                if let Some(lang) = value {
                    let updated = client
                        .request_json(
                            reqwest::Method::PUT,
                            &["api", "v1", "system", "settings"],
                            &[],
                            Some(json!({ "ui_language": lang })),
                        )
                        .await?;
                    let chosen = updated["ui_language"].as_str().unwrap_or(&lang).to_string();
                    Ok(CtlOutput {
                        json: json!({ "language": chosen }),
                        human: format!("Language: {chosen}"),
                    })
                } else {
                    let settings = client
                        .request_json(
                            reqwest::Method::GET,
                            &["api", "v1", "system", "settings"],
                            &[],
                            None,
                        )
                        .await?;
                    let chosen = settings["ui_language"].as_str().unwrap_or("en").to_string();
                    Ok(CtlOutput {
                        json: json!({ "language": chosen }),
                        human: format!("Language: {chosen}"),
                    })
                }
            }
        SettingsCmd::Get { keys, full, all: _ } => {
            let mut res = client
                .request_json(
                    reqwest::Method::GET,
                    &["api", "v1", "system", "settings"],
                    &[],
                    None,
                )
                .await?;
            if let Some(filter_keys) = keys.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let wanted: Vec<&str> = filter_keys
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                if let Some(obj) = res.as_object_mut() {
                    obj.retain(|k, _| wanted.iter().any(|w| w == k));
                }
            }
            let mut lines = Vec::new();
            if let Some(obj) = res.as_object() {
                if obj.is_empty() {
                    lines.push("No matching settings found.".to_string());
                } else {
                    for (k, v) in obj {
                        let rendered = if full {
                            serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string())
                        } else {
                            v.to_string()
                        };
                        lines.push(format!("{k} = {rendered}"));
                    }
                }
            }
            Ok(CtlOutput {
                json: res,
                human: lines.join("\n"),
            })
        }
        SettingsCmd::Describe { group } => {
            let mut q = Vec::new();
            if let Some(g) = group {
                q.push(("group", g));
            }
            let res = client
                .request_json(
                    reqwest::Method::GET,
                    &["api", "v1", "system", "settings", "schema"],
                    &q,
                    None,
                )
                .await?;
            let mut lines = vec!["KEY                  GROUP      TYPE     WRITABLE  DESCRIPTION".to_string()];
            if let Some(arr) = res["settings"].as_array() {
                for s in arr {
                    lines.push(format!(
                        "{:<19}  {:<9}  {:<7}  {:<8}  {}",
                        s["key"].as_str().unwrap_or("-"),
                        s["group"].as_str().unwrap_or("-"),
                        s["type"].as_str().unwrap_or("-"),
                        s["writable"],
                        s["description"].as_str().unwrap_or("")
                    ));
                }
            }
            Ok(CtlOutput {
                json: res,
                human: lines.join("\n"),
            })
        }
        SettingsCmd::Set {
            key,
            value,
            force: _,
        } => {
            let parsed_val: Value = serde_json::from_str(&value)
                .unwrap_or_else(|_| Value::String(value.clone()));
            let mut patch = serde_json::Map::new();
            patch.insert(key.clone(), parsed_val.clone());
            let res = client
                .request_json(
                    reqwest::Method::PUT,
                    &["api", "v1", "system", "settings"],
                    &[],
                    Some(Value::Object(patch)),
                )
                .await?;
            let updated_val = res.get(&key).cloned().unwrap_or(parsed_val);
            Ok(CtlOutput {
                json: json!({
                    "key": key,
                    "value": updated_val,
                    "settings": res,
                }),
                human: format!("Updated setting '{key}' = {updated_val}"),
            })
        }
    }
}

pub async fn run_db(
    client: &HelmCtlClient,
    collection: String,
    id: Option<String>,
    limit: usize,
    offset: usize,
) -> Result<CtlOutput> {
    let res = client
        .request_json(
            reqwest::Method::POST,
            &["api", "v1", "system", "db-export"],
            &[],
            Some(json!({
                "collection": collection,
                "id": id,
                "limit": limit,
                "offset": offset,
            })),
        )
        .await?;
    let count = res["count"].as_u64().unwrap_or(0);
    let col = res["collection"]
        .as_str()
        .unwrap_or(&collection)
        .to_string();
    Ok(CtlOutput {
        json: res,
        human: format!("Collection '{col}': {count} record(s) (read-only export)"),
    })
}

pub async fn run_tool_help(
    client: &HelmCtlClient,
    tool: String,
    topic: Option<String>,
) -> Result<CtlOutput> {
    let mut q = Vec::new();
    if let Some(t) = topic {
        q.push(("topic", t));
    }
    let res = client
        .request_json(
            reqwest::Method::GET,
            &["api", "v1", "system", "tool-help", &tool],
            &q,
            None,
        )
        .await?;
    let out_text = res["output"].as_str().unwrap_or("").to_string();
    Ok(CtlOutput {
        json: res,
        human: out_text,
    })
}

pub async fn run_api(client: &HelmCtlClient, cmd: ApiCmd) -> Result<CtlOutput> {
    match cmd {
        ApiCmd::List {
            tag,
            all: _,
            compact,
        } => {
            let spec = client
                .request_json(reqwest::Method::GET, &["api", "v1", "openapi.json"], &[], None)
                .await?;
            let mut ops = Vec::new();
            if let Some(paths) = spec.get("paths").and_then(|v| v.as_object()) {
                for (path, methods) in paths {
                    if let Some(mobj) = methods.as_object() {
                        for (method, def) in mobj {
                            let tags: Vec<String> = def
                                .get("tags")
                                .and_then(|v| v.as_array())
                                .map(|a| {
                                    a.iter()
                                        .filter_map(|t| t.as_str().map(str::to_string))
                                        .collect()
                                })
                                .unwrap_or_default();
                            if let Some(want_tag) = tag.as_deref() {
                                if !tags
                                    .iter()
                                    .any(|t| t.eq_ignore_ascii_case(want_tag))
                                {
                                    continue;
                                }
                            }
                            let summary = def
                                .get("summary")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            ops.push(json!({
                                "method": method.to_ascii_uppercase(),
                                "path": path,
                                "tags": tags,
                                "summary": summary,
                            }));
                        }
                    }
                }
            }
            ops.sort_by(|a, b| {
                a["path"]
                    .as_str()
                    .cmp(&b["path"].as_str())
                    .then_with(|| a["method"].as_str().cmp(&b["method"].as_str()))
            });
            let lines: Vec<String> = ops
                .iter()
                .map(|o| {
                    if compact {
                        format!(
                            "{:<6} {}",
                            o["method"].as_str().unwrap_or(""),
                            o["path"].as_str().unwrap_or("")
                        )
                    } else {
                        format!(
                            "{:<6} {:<42} {}",
                            o["method"].as_str().unwrap_or(""),
                            o["path"].as_str().unwrap_or(""),
                            o["summary"].as_str().unwrap_or("")
                        )
                    }
                })
                .collect();
            Ok(CtlOutput {
                json: json!({
                    "count": ops.len(),
                    "operations": ops,
                }),
                human: lines.join("\n"),
            })
        }
        ApiCmd::Describe {
            operation,
            method,
            schema,
        } => {
            let spec = client
                .request_json(reqwest::Method::GET, &["api", "v1", "openapi.json"], &[], None)
                .await?;
            let needle = operation.trim().trim_start_matches("/api/v1");
            let method_filter = method.as_deref().map(|m| m.trim().to_ascii_lowercase());
            let mut matched = Vec::new();
            if let Some(paths) = spec.get("paths").and_then(|v| v.as_object()) {
                for (path, methods) in paths {
                    let path_match = path == needle
                        || path.eq_ignore_ascii_case(needle)
                        || path.contains(needle);
                    if !path_match {
                        continue;
                    }
                    if let Some(mobj) = methods.as_object() {
                        for (m, def) in mobj {
                            if method_filter
                                .as_deref()
                                .is_some_and(|mf| mf != m.to_ascii_lowercase())
                            {
                                continue;
                            }
                            matched.push(json!({
                                "method": m.to_ascii_uppercase(),
                                "path": path,
                                "definition": def,
                            }));
                        }
                    }
                }
            }
            if matched.is_empty() {
                return Err(anyhow!("No OpenAPI operation matching '{operation}'"));
            }
            let payload = if matched.len() == 1 {
                matched[0].clone()
            } else {
                json!({ "matches": matched })
            };
            let human = if schema {
                serde_json::to_string_pretty(&payload)?
            } else {
                matched
                    .iter()
                    .map(|m| {
                        format!(
                            "{} {} — {}",
                            m["method"].as_str().unwrap_or(""),
                            m["path"].as_str().unwrap_or(""),
                            m["definition"]["summary"].as_str().unwrap_or("")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok(CtlOutput {
                json: payload,
                human,
            })
        }
        ApiCmd::Call {
            path,
            method,
            data,
            use_token,
        } => {
            let body: Option<Value> = match data {
                Some(raw) => {
                    let text = if let Some(fpath) = raw.strip_prefix('@') {
                        std::fs::read_to_string(fpath)
                            .with_context(|| format!("Failed reading request body file '{fpath}'"))?
                    } else {
                        raw
                    };
                    Some(
                        serde_json::from_str(&text)
                            .with_context(|| "Request --data must be valid JSON")?,
                    )
                }
                None => None,
            };
            let verb = method
                .unwrap_or_else(|| if body.is_some() { "POST".into() } else { "GET".into() })
                .trim()
                .to_ascii_uppercase();
            let req_method = reqwest::Method::from_bytes(verb.as_bytes())
                .map_err(|_| anyhow!("Invalid HTTP method '{verb}'"))?;

            let norm_path = path.trim();
            let full_path = if norm_path.starts_with("/api/") || norm_path == "/health" {
                norm_path.to_string()
            } else if norm_path.starts_with('/') {
                format!("/api/v1{norm_path}")
            } else {
                format!("/api/v1/{norm_path}")
            };

            let res = client
                .request_raw_path(req_method, &full_path, body, use_token)
                .await?;
            let human = serde_json::to_string_pretty(&res)?;
            Ok(CtlOutput { json: res, human })
        }
    }
}

/// Generate shell completion scripts by walking Clap's `Command` tree (zero external crates).
pub fn generate_completions(shell: CompletionShell) -> CtlOutput {
    let cmd = crate::Cli::command();
    let top_subs: Vec<String> = cmd
        .get_subcommands()
        .map(|s| s.get_name().to_string())
        .collect();
    let ctl_subs: Vec<String> = cmd
        .find_subcommand("ctl")
        .map(|c| {
            c.get_subcommands()
                .map(|s| s.get_name().to_string())
                .collect()
        })
        .unwrap_or_default();
    let ctl_flags: Vec<String> = cmd
        .find_subcommand("ctl")
        .map(|c| {
            c.get_arguments()
                .filter_map(|a| a.get_long().map(|l| format!("--{l}")))
                .collect()
        })
        .unwrap_or_default();

    let script = match shell {
        CompletionShell::Bash => format!(
            r#"# bash completion for helm
_helm_completions() {{
    local cur prev words cword
    cur="${{COMP_WORDS[COMP_CWORD]}}"
    if [[ ${{COMP_CWORD}} -eq 1 ]]; then
        COMPREPLY=( $(compgen -W "{top}" -- "$cur") )
        return 0
    fi
    if [[ "${{COMP_WORDS[1]}}" == "ctl" ]]; then
        if [[ "$cur" == -* ]]; then
            COMPREPLY=( $(compgen -W "{flags}" -- "$cur") )
        else
            COMPREPLY=( $(compgen -W "{ctl}" -- "$cur") )
        fi
        return 0
    fi
}}
complete -F _helm_completions helm
"#,
            top = top_subs.join(" "),
            ctl = ctl_subs.join(" "),
            flags = ctl_flags.join(" "),
        ),
        CompletionShell::Zsh => format!(
            r#"#compdef helm
_helm() {{
  local -a top_cmds ctl_cmds ctl_flags
  top_cmds=({top})
  ctl_cmds=({ctl})
  ctl_flags=({flags})
  if (( CURRENT == 2 )); then
    compadd -a top_cmds
  elif [[ "${{words[2]}}" == "ctl" ]]; then
    if [[ "${{words[CURRENT]}}" == -* ]]; then
      compadd -a ctl_flags
    else
      compadd -a ctl_cmds
    fi
  fi
}}
compdef _helm helm
"#,
            top = top_subs.join(" "),
            ctl = ctl_subs.join(" "),
            flags = ctl_flags.join(" "),
        ),
        CompletionShell::Fish => {
            let mut lines = vec!["# fish completion for helm".to_string()];
            for s in &top_subs {
                lines.push(format!("complete -c helm -n '__fish_use_subcommand' -a '{s}'"));
            }
            for s in &ctl_subs {
                lines.push(format!(
                    "complete -c helm -n '__fish_seen_subcommand_from ctl' -a '{s}'"
                ));
            }
            for f in &ctl_flags {
                let bare = f.trim_start_matches("--");
                lines.push(format!(
                    "complete -c helm -n '__fish_seen_subcommand_from ctl' -l '{bare}'"
                ));
            }
            lines.join("\n") + "\n"
        }
        CompletionShell::Powershell => format!(
            r#"# PowerShell completion for helm
Register-ArgumentCompleter -Native -CommandName helm -ScriptBlock {{
    param($wordToComplete, $commandAst, $cursorPosition)
    $top = @({top})
    $ctl = @({ctl})
    $flags = @({flags})
    $tokens = $commandAst.ToString().Split(' ', [System.StringSplitOptions]::RemoveEmptyEntries)
    $pool = if ($tokens.Count -le 2 -and $tokens[0] -eq 'helm' -and $tokens[1] -ne 'ctl') {{
        $top
    }} elseif ($wordToComplete.StartsWith('-')) {{
        $flags
    }} else {{
        $ctl
    }}
    $pool | Where-Object {{ $_ -like "$wordToComplete*" }} | ForEach-Object {{
        [System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterValue', $_)
    }}
}}
"#,
            top = top_subs
                .iter()
                .map(|s| format!("'{s}'"))
                .collect::<Vec<_>>()
                .join(", "),
            ctl = ctl_subs
                .iter()
                .map(|s| format!("'{s}'"))
                .collect::<Vec<_>>()
                .join(", "),
            flags = ctl_flags
                .iter()
                .map(|s| format!("'{s}'"))
                .collect::<Vec<_>>()
                .join(", "),
        ),
    };

    CtlOutput {
        json: json!({
            "shell": format!("{shell:?}").to_ascii_lowercase(),
            "script": script,
        }),
        human: script,
    }
}
