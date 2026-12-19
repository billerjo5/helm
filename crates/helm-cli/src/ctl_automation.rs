use crate::ctl::{CtlOutput, HelmCtlClient};
use anyhow::{bail, Context, Result};
use clap::Subcommand;
use reqwest::Method;
use serde_json::{json, Value};

#[derive(Subcommand, Debug, Clone)]
pub enum AutomationsCmd {
    /// List saved rules.
    List,
    /// Inspect one rule with its schedule and targets.
    Get { id: String },
    /// Save a complete rule using a JSON object or @path.
    Create { rule: String },
    /// Change the name without changing targets.
    Rename { id: String, name: String },
    /// Patch a rule using a JSON object or @path.
    Update { id: String, patch: String },
    /// Remove an inactive rule and its run history.
    Delete { id: String },
    /// Show the latest runs for one rule.
    Runs { id: String },
    /// Launch once. Overrides never change the saved rule.
    Run {
        id: String,
        #[arg(long, value_delimiter = ',')]
        library: Vec<String>,
        #[arg(long, value_delimiter = ',', conflicts_with = "node_name")]
        node: Vec<String>,
        #[arg(long, value_delimiter = ',')]
        node_name: Vec<String>,
        /// Merge a JSON object or @path into the default payload.
        #[arg(long)]
        payload: Option<String>,
        #[arg(long, num_args=0..=1, default_missing_value="true", require_equals=true)]
        immediate: Option<bool>,
        #[arg(long, num_args=0..=1, default_missing_value="true", require_equals=true)]
        bypass_worker_limits: Option<bool>,
        #[arg(long, num_args=0..=1, default_missing_value="true", require_equals=true)]
        bypass_staged_file_limit: Option<bool>,
    },
}

fn object(arg: &str) -> Result<Value> {
    let text = match arg.strip_prefix('@') {
        Some(path) => std::fs::read_to_string(path).context("Reading JSON file")?,
        None => arg.to_owned(),
    };
    let value: Value = serde_json::from_str(&text)?;
    if !value.is_object() {
        bail!("Expected a JSON object");
    }
    Ok(value)
}

pub async fn execute(client: &HelmCtlClient, cmd: AutomationsCmd) -> Result<CtlOutput> {
    use AutomationsCmd::*;
    let (method, id, suffix, body) = match cmd {
        List => (Method::GET, None, None, None),
        Get { id } => (Method::GET, Some(id), None, None),
        Create { rule } => (Method::POST, None, None, Some(object(&rule)?)),
        Rename { id, name } => (Method::PATCH, Some(id), None, Some(json!({"name":name}))),
        Update { id, patch } => (Method::PATCH, Some(id), None, Some(object(&patch)?)),
        Delete { id } => (Method::DELETE, Some(id), None, None),
        Runs { id } => (Method::GET, Some(id), Some("runs"), None),
        Run {
            id,
            library,
            node,
            node_name,
            payload,
            immediate,
            bypass_worker_limits,
            bypass_staged_file_limit,
        } => {
            let mut options = json!({});
            for (key, ids) in [
                ("libraryIds", library),
                ("targetNodeIds", node),
                ("targetNodeNames", node_name),
            ] {
                if !ids.is_empty() {
                    options[key] = json!(ids);
                }
            }
            if let Some(raw) = payload {
                options["payload"] = object(&raw)?;
            }
            for (key, flag) in [
                ("executeImmediately", immediate),
                ("bypassWorkerLimits", bypass_worker_limits),
                ("bypassStagedFileLimit", bypass_staged_file_limit),
            ] {
                if let Some(value) = flag {
                    options[key] = json!(value);
                }
            }
            (Method::POST, Some(id), Some("run"), Some(options))
        }
    };
    let mut path = vec!["api", "v1", "automations"];
    if let Some(ref id) = id {
        if id.trim().is_empty() {
            bail!("Expected an automation ID");
        }
        path.push(id);
    }
    if let Some(suffix) = suffix {
        path.push(suffix);
    }
    let json = client.request_json(method, &path, &[], body).await?;
    let human = if id.is_none() && json.is_array() {
        let rules = json.as_array().unwrap();
        if rules.is_empty() {
            "No automations configured.".to_owned()
        } else {
            rules
                .iter()
                .map(|a| {
                    format!(
                        "{}  {}  ({})",
                        a["id"].as_str().unwrap_or(""),
                        a["name"].as_str().unwrap_or(""),
                        if a["enabled"] == true {
                            "enabled"
                        } else {
                            "disabled"
                        }
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
    } else {
        serde_json::to_string_pretty(&json)?
    };
    Ok(CtlOutput { json, human })
}
