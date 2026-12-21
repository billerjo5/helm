use std::path::PathBuf;

use anyhow::{anyhow, Context, Result};
use clap::Subcommand;
use reqwest::Method;
use serde_json::{json, Value};

use crate::ctl::{CtlOutput, HelmCtlClient};

#[derive(Subcommand, Debug, Clone)]
pub enum DashboardCmd {
    /// List saved custom dashboards in the shared workspace
    List,
    /// Show a single saved dashboard by ID, or the full workspace when omitted
    Get {
        /// Optional dashboard layout ID
        id: Option<String>,
    },
    /// Create or update a dashboard layout in the shared workspace
    Save {
        /// Layout ID (letters, numbers, underscores, hyphens)
        #[arg(long)]
        id: Option<String>,
        /// Human-readable dashboard title
        #[arg(long)]
        name: Option<String>,
        /// Inline JSON array of widgets (e.g. '[{"id":"w1","kind":"kpi_cards"}]')
        #[arg(long)]
        widgets_json: Option<String>,
        /// JSON file containing either a single layout object or a full workspace payload
        #[arg(long)]
        file: Option<PathBuf>,
        /// Expected workspace revision (defaults to the latest fetched revision)
        #[arg(long)]
        revision: Option<String>,
    },
    /// Delete a saved custom dashboard by ID
    Delete { id: String },
    /// Hide (or restore with --show) an offline node from dashboard statistics
    HideNode {
        node_id: String,
        /// Restore the node instead of hiding it
        #[arg(long)]
        show: bool,
    },
    /// Restrict or open shared dashboard layout editing to administrators
    AdminOnly {
        /// true to restrict edits to admins, false to allow operators
        #[arg(action = clap::ArgAction::Set)]
        enabled: bool,
    },
}

pub async fn execute_dashboard(client: &HelmCtlClient, cmd: DashboardCmd) -> Result<CtlOutput> {
    match cmd {
        DashboardCmd::List => {
            let ws = client
                .request_json(Method::GET, &["api", "v1", "dashboards", "workspace"], &[], None)
                .await?;
            let layouts = ws["layouts"].as_array().cloned().unwrap_or_default();
            let mut lines = vec![format!(
                "Workspace revision: {} · adminOnly: {} · {} dashboard(s) · {} hidden node(s)",
                ws["revision"].as_str().filter(|s| !s.is_empty()).unwrap_or("(initial)"),
                ws["adminOnly"].as_bool().unwrap_or(false),
                layouts.len(),
                ws["hiddenNodes"].as_array().map(|a| a.len()).unwrap_or(0),
            )];
            for l in &layouts {
                let wcount = l["widgets"].as_array().map(|a| a.len()).unwrap_or(0);
                lines.push(format!(
                    "  {}  {}  ({} widgets)",
                    l["id"].as_str().unwrap_or("?"),
                    l["name"].as_str().unwrap_or("?"),
                    wcount
                ));
            }
            Ok(CtlOutput {
                json: ws,
                human: lines.join("\n"),
            })
        }
        DashboardCmd::Get { id } => {
            let ws = client
                .request_json(Method::GET, &["api", "v1", "dashboards", "workspace"], &[], None)
                .await?;
            if let Some(target_id) = id {
                let layout = ws["layouts"]
                    .as_array()
                    .and_then(|arr| arr.iter().find(|l| l["id"].as_str() == Some(target_id.as_str())))
                    .cloned()
                    .ok_or_else(|| anyhow!("Dashboard layout '{target_id}' not found"))?;
                let human = format!(
                    "{} ({}) — {} widget(s)",
                    layout["name"].as_str().unwrap_or("?"),
                    target_id,
                    layout["widgets"].as_array().map(|a| a.len()).unwrap_or(0)
                );
                Ok(CtlOutput { json: layout, human })
            } else {
                let human = serde_json::to_string_pretty(&ws)?;
                Ok(CtlOutput { json: ws, human })
            }
        }
        DashboardCmd::Save {
            id,
            name,
            widgets_json,
            file,
            revision,
        } => {
            let mut ws = client
                .request_json(Method::GET, &["api", "v1", "dashboards", "workspace"], &[], None)
                .await?;
            if let Some(rev) = revision {
                ws["revision"] = json!(rev);
            }
            if let Some(path) = file {
                let raw = std::fs::read_to_string(&path)
                    .with_context(|| format!("Failed to read {}", path.display()))?;
                let parsed: Value = serde_json::from_str(&raw)
                    .with_context(|| format!("Invalid JSON in {}", path.display()))?;
                if parsed.get("layouts").is_some() {
                    let rev = ws["revision"].clone();
                    ws = parsed;
                    if ws.get("revision").and_then(|v| v.as_str()).is_none() {
                        ws["revision"] = rev;
                    }
                } else {
                    upsert_layout(&mut ws, parsed)?;
                }
            } else {
                let layout_id = id.ok_or_else(|| anyhow!("Provide --id or --file"))?;
                let layout_name = name.unwrap_or_else(|| layout_id.clone());
                let widgets: Value = match widgets_json {
                    Some(raw) => serde_json::from_str(&raw).context("Invalid --widgets-json")?,
                    None => json!([
                        {"id": "kpi", "kind": "kpi_cards", "span": 2},
                        {"id": "workers", "kind": "active_workers", "span": 2}
                    ]),
                };
                upsert_layout(
                    &mut ws,
                    json!({
                        "id": layout_id,
                        "name": layout_name,
                        "widgets": widgets,
                    }),
                )?;
            }
            let saved = client
                .request_json(
                    Method::PUT,
                    &["api", "v1", "dashboards", "workspace"],
                    &[],
                    Some(ws),
                )
                .await?;
            let human = format!(
                "Saved dashboard workspace (revision {}, {} layout(s))",
                saved["revision"].as_str().unwrap_or("?"),
                saved["layouts"].as_array().map(|a| a.len()).unwrap_or(0)
            );
            Ok(CtlOutput { json: saved, human })
        }
        DashboardCmd::Delete { id } => {
            let mut ws = client
                .request_json(Method::GET, &["api", "v1", "dashboards", "workspace"], &[], None)
                .await?;
            let layouts = ws["layouts"]
                .as_array_mut()
                .ok_or_else(|| anyhow!("Workspace missing layouts array"))?;
            let before = layouts.len();
            layouts.retain(|l| l["id"].as_str() != Some(id.as_str()));
            if layouts.len() == before {
                return Err(anyhow!("Dashboard layout '{id}' not found"));
            }
            let saved = client
                .request_json(
                    Method::PUT,
                    &["api", "v1", "dashboards", "workspace"],
                    &[],
                    Some(ws),
                )
                .await?;
            Ok(CtlOutput {
                json: saved,
                human: format!("Deleted dashboard '{id}'"),
            })
        }
        DashboardCmd::HideNode { node_id, show } => {
            let mut ws = client
                .request_json(Method::GET, &["api", "v1", "dashboards", "workspace"], &[], None)
                .await?;
            let hidden = ws["hiddenNodes"]
                .as_array_mut()
                .ok_or_else(|| anyhow!("Workspace missing hiddenNodes array"))?;
            if show {
                hidden.retain(|v| v.as_str() != Some(node_id.as_str()));
            } else if !hidden.iter().any(|v| v.as_str() == Some(node_id.as_str())) {
                hidden.push(json!(node_id));
            }
            let saved = client
                .request_json(
                    Method::PUT,
                    &["api", "v1", "dashboards", "workspace"],
                    &[],
                    Some(ws),
                )
                .await?;
            let action = if show { "Restored" } else { "Hidden" };
            Ok(CtlOutput {
                json: saved,
                human: format!("{action} node '{node_id}' in dashboard statistics"),
            })
        }
        DashboardCmd::AdminOnly { enabled } => {
            let mut ws = client
                .request_json(Method::GET, &["api", "v1", "dashboards", "workspace"], &[], None)
                .await?;
            ws["adminOnly"] = json!(enabled);
            let saved = client
                .request_json(
                    Method::PUT,
                    &["api", "v1", "dashboards", "workspace"],
                    &[],
                    Some(ws),
                )
                .await?;
            Ok(CtlOutput {
                json: saved,
                human: format!("Dashboard workspace adminOnly set to {enabled}"),
            })
        }
    }
}

fn upsert_layout(ws: &mut Value, layout: Value) -> Result<()> {
    let target_id = layout["id"]
        .as_str()
        .ok_or_else(|| anyhow!("Layout object requires an 'id' string"))?
        .to_string();
    let layouts = ws["layouts"]
        .as_array_mut()
        .ok_or_else(|| anyhow!("Workspace missing layouts array"))?;
    if let Some(existing) = layouts
        .iter_mut()
        .find(|l| l["id"].as_str() == Some(target_id.as_str()))
    {
        *existing = layout;
    } else {
        layouts.push(layout);
    }
    Ok(())
}
