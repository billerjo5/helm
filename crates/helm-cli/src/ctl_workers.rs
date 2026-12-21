use crate::{
    ctl::{CtlOutput, HelmCtlClient},
    ctl_recovery::output,
};
use anyhow::{bail, ensure, Context, Result};
use clap::{Subcommand, ValueEnum};
use reqwest::Method;
use serde_json::{json, Value};

#[derive(Clone, Debug, Subcommand)]
pub enum NodeCmd {
    List,
    Get {
        id: String,
        field: Option<String>,
    },
    Status {
        id: String,
    },
    Encoders {
        id: String,
    },
    /// Exit with a nonzero status when the node is missing or offline.
    Check {
        id: String,
    },
    Pause {
        id: String,
    },
    Resume {
        id: String,
    },
    /// Update one node property or workerLimits.<key> using a JSON value.
    Set {
        id: String,
        key: String,
        value: String,
    },
    /// Restart an idle remote agent with its original arguments.
    Restart {
        id: String,
    },
    /// Stop an idle remote agent. Start it on the host to reconnect.
    Disconnect {
        id: String,
    },
    Schedule {
        #[command(subcommand)]
        cmd: Schedule,
    },
    Libraries {
        #[command(subcommand)]
        cmd: Libraries,
    },
    Tags {
        #[command(subcommand)]
        cmd: Tags,
    },
    /// Check node version compatibility against the running server
    VersionCheck {
        /// Optional node version string to test (e.g. 0.1.0)
        #[arg(long)]
        version: Option<String>,
        /// Optional node ID filter
        #[arg(long)]
        node_id: Option<String>,
        #[arg(long)]
        os: Option<String>,
        #[arg(long)]
        arch: Option<String>,
    },
}
#[derive(Clone, Debug, Subcommand)]
pub enum Schedule {
    Show {
        id: String,
    },
    /// Accept a 168-element JSON boolean array, Sunday first.
    Set {
        id: String,
        hours: String,
    },
    /// Block a range of hours. Indices are 0 through 167 inclusive.
    Pause {
        id: String,
        start: usize,
        end: Option<usize>,
    },
    On {
        id: String,
    },
    Off {
        id: String,
    },
}
#[derive(Clone, Debug, Subcommand)]
pub enum Libraries {
    Show { id: String },
    Skip { id: String, library: String },
    Allow { id: String, library: String },
    Clear { id: String },
}
#[derive(Clone, Debug, Subcommand)]
pub enum Tags {
    Show {
        id: String,
    },
    Add {
        id: String,
        tag: String,
    },
    Remove {
        id: String,
        tag: String,
    },
    Set {
        id: String,
        #[arg(required = true, value_delimiter = ',')]
        tags: Vec<String>,
    },
    Clear {
        id: String,
    },
}
#[derive(Clone, Debug, ValueEnum)]
pub enum Slot {
    TranscodeCpu,
    TranscodeGpu,
    HealthCpu,
    HealthGpu,
}
#[derive(Clone, Debug, Subcommand)]
pub enum WorkerCmd {
    List,
    /// Stop the assigned job and its encoder using the normal job cancellation path.
    #[command(visible_alias = "kill")]
    Cancel {
        job_id: String,
    },
    /// Let an assignment finish and reduce its base class count by one.
    Retire {
        job_id: String,
    },
    Limit {
        id: String,
        #[arg(value_enum)]
        class: Slot,
        #[arg(value_parser=clap::value_parser!(u32).range(0..=32))]
        count: u32,
    },
}
async fn nodes(client: &HelmCtlClient) -> Result<Value> {
    client
        .request_json(Method::GET, &["api", "v1", "nodes"], &[], None)
        .await
}
async fn find(client: &HelmCtlClient, id: &str) -> Result<Value> {
    nodes(client)
        .await?
        .as_array()
        .context("Expected nodes")?
        .iter()
        .find(|n| n["id"] == id)
        .cloned()
        .context("Unknown node ID")
}
async fn patch(client: &HelmCtlClient, id: &str, change: Value) -> Result<CtlOutput> {
    output(
        client
            .request_json(
                Method::PATCH,
                &["api", "v1", "nodes", id],
                &[],
                Some(change),
            )
            .await?,
    )
}
async fn live(client: &HelmCtlClient) -> Result<Value> {
    client
        .request_json(Method::GET, &["api", "v1", "workers"], &[], None)
        .await
}
fn values(data: &Value) -> Result<Vec<String>> {
    Ok(serde_json::from_value(data.clone())?)
}
fn add(items: &mut Vec<String>, item: String) -> Result<()> {
    ensure!(!item.trim().is_empty(), "Value cannot be empty");
    if !items.contains(&item) {
        items.push(item);
    }
    Ok(())
}

pub async fn worker(c: &HelmCtlClient, cmd: WorkerCmd) -> Result<CtlOutput> {
    match cmd {
        WorkerCmd::List => output(live(c).await?),
        WorkerCmd::Retire { job_id } => output(
            c.request_json(
                Method::POST,
                &["api", "v1", "workers", &job_id, "retire"],
                &[],
                None,
            )
            .await?,
        ),
        WorkerCmd::Cancel { job_id } => {
            let result = c
                .request_json(
                    Method::POST,
                    &["api", "v1", "jobs", &job_id, "cancel"],
                    &[],
                    None,
                )
                .await?;
            ensure!(result["cancelled"] == true, "Job is no longer cancellable");
            output(result)
        }
        WorkerCmd::Limit { id, class, count } => {
            let key = match class {
                Slot::TranscodeCpu => "transcodeCpu",
                Slot::TranscodeGpu => "transcodeGpu",
                Slot::HealthCpu => "healthCheck",
                Slot::HealthGpu => "healthCheckGpu",
            };
            patch(c, &id, json!({"workerLimits":{(key):count}})).await
        }
    }
}

pub async fn node(c: &HelmCtlClient, cmd: NodeCmd) -> Result<CtlOutput> {
    match cmd {
        NodeCmd::List => output(nodes(c).await?),
        NodeCmd::VersionCheck {
            version,
            node_id,
            os,
            arch,
        } => output(
            c.request_json(
                Method::POST,
                &["api", "v1", "nodes", "version-check"],
                &[],
                Some(json!({
                    "nodeVersion": version,
                    "nodeId": node_id,
                    "os": os,
                    "arch": arch,
                })),
            )
            .await?,
        ),
        NodeCmd::Get { id, field } => {
            let n = find(c, &id).await?;
            let mut current = &n;
            if let Some(field) = field {
                for part in field.split('.') {
                    current = current.get(part).context("Unknown property")?;
                }
            }
            output(current.clone())
        }
        NodeCmd::Encoders { id } => {
            output(find(c, &id).await?["capabilities"]["hwEncoders"].clone())
        }
        NodeCmd::Status { id } => {
            let n = find(c, &id).await?;
            let mut active = live(c).await?;
            if let Some(items) = active.as_array_mut() {
                items.retain(|item| item["job"]["nodeId"] == id);
            }
            let sessions = c
                .request_json(Method::GET, &["api", "v1", "nodes", "sessions"], &[], None)
                .await?;
            output(json!({"node":n,"session":sessions[&id],"workers":active}))
        }
        NodeCmd::Check { id } => {
            let n = find(c, &id).await?;
            ensure!(n["status"] == "online", "Node is offline");
            output(json!({"id":id,"online":true}))
        }
        NodeCmd::Pause { id } => patch(c, &id, json!({"paused":true})).await,
        NodeCmd::Resume { id } => patch(c, &id, json!({"paused":false})).await,
        NodeCmd::Set { id, key, value } => {
            let n = find(c, &id).await?;
            let val: Value = serde_json::from_str(&value).unwrap_or_else(|_| Value::String(value));
            ensure!(!val.is_null(), "Null does not update node settings");
            let patch_data = if let Some(prop) = key.strip_prefix("workerLimits.") {
                ensure!(
                    n["workerLimits"].get(prop).is_some(),
                    "Unknown worker limit"
                );
                json!({"workerLimits":{(prop):val}})
            } else {
                ensure!(
                    matches!(
                        key.as_str(),
                        "priority"
                            | "name"
                            | "tags"
                            | "paused"
                            | "storageMode"
                            | "allowedLibraryIds"
                            | "pathMappings"
                            | "schedule"
                    ),
                    "Unknown or read-only field"
                );
                json!({(key):val})
            };
            patch(c, &id, patch_data).await
        }
        NodeCmd::Disconnect { ref id } | NodeCmd::Restart { ref id } => {
            let action = if matches!(cmd, NodeCmd::Restart { .. }) {
                "restart"
            } else {
                "disconnect"
            };
            output(
                c.request_json(Method::POST, &["api", "v1", "nodes", id, action], &[], None)
                    .await?,
            )
        }
        NodeCmd::Schedule { cmd } => {
            match cmd {
                Schedule::Show { id } => {
                    let n = find(c, &id).await?;
                    output(
                        json!({"schedule":n["schedule"],"disabled":n["workerLimits"]["scheduleDisabled"],"hourlySlots":n["workerLimits"]["hourlySlots"]}),
                    )
                }
                Schedule::Set { id, hours } => {
                    let data: Vec<bool> = serde_json::from_str(&hours)?;
                    ensure!(data.len() == 168, "Expected 168 boolean hours");
                    patch(c, &id, json!({"schedule":data})).await
                }
                Schedule::Pause { id, start, end } => {
                    let mut sched: Vec<bool> =
                        serde_json::from_value(find(c, &id).await?["schedule"].clone())?;
                    let end = end.unwrap_or(start);
                    ensure!(
                        start <= end && end < 168 && sched.len() == 168,
                        "Expected a valid range from 0 to 167"
                    );
                    sched[start..=end].fill(false);
                    patch(c, &id, json!({"schedule":sched})).await
                }
                Schedule::On { ref id } | Schedule::Off { ref id } => patch(
                    c,
                    id,
                    json!({"workerLimits":{"scheduleDisabled":matches!(cmd,Schedule::Off{..})}}),
                )
                .await,
            }
        }
        NodeCmd::Libraries { cmd } => {
            let id = match &cmd {
                Libraries::Show { id }
                | Libraries::Skip { id, .. }
                | Libraries::Allow { id, .. }
                | Libraries::Clear { id } => id.clone(),
            };
            let n = find(c, &id).await?;
            let mut excluded = values(&n["workerLimits"]["excludedLibraryIds"])?;
            match cmd {
                Libraries::Show { .. } => {
                    return output(json!({"excluded":excluded,"allowed":n["allowedLibraryIds"]}))
                }
                Libraries::Skip { library, .. } => add(&mut excluded, library)?,
                Libraries::Allow { library, .. } => {
                    let allowed = values(&n["allowedLibraryIds"])?;
                    if !allowed.is_empty() && !allowed.contains(&library) {
                        bail!("Update the explicit library allowlist first");
                    }
                    excluded.retain(|s| s != &library);
                }
                Libraries::Clear { .. } => excluded.clear(),
            }
            patch(
                c,
                &id,
                json!({"workerLimits":{"excludedLibraryIds":excluded}}),
            )
            .await
        }
        NodeCmd::Tags { cmd } => {
            let id = match &cmd {
                Tags::Show { id }
                | Tags::Add { id, .. }
                | Tags::Remove { id, .. }
                | Tags::Set { id, .. }
                | Tags::Clear { id } => id.clone(),
            };
            let mut tags = values(&find(c, &id).await?["tags"])?;
            match cmd {
                Tags::Show { .. } => return output(json!(tags)),
                Tags::Add { tag, .. } => add(&mut tags, tag)?,
                Tags::Remove { tag, .. } => tags.retain(|s| s != &tag),
                Tags::Set { tags: next, .. } => tags = next,
                Tags::Clear { .. } => tags.clear(),
            }
            patch(c, &id, json!({"tags":tags})).await
        }
    }
}
