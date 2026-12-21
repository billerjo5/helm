use super::{CtlOutput, HelmCtlClient};
use anyhow::{bail, ensure, Context, Result};
use clap::Subcommand;
use reqwest::Method;
use serde_json::{json, Value};
use std::path::PathBuf;

#[derive(Clone, Debug, Subcommand)]
pub enum PluginCmd {
    Search {
        #[arg(default_value = "")]
        query: String,
    },
    Get {
        slug: String,
    },
    Source {
        slug: String,
    },
    /// Replace the source of a trusted installed plugin. Use - for stdin.
    Save {
        slug: String,
        file: PathBuf,
    },
    Delete {
        slug: String,
    },
    CopyToLocal {
        slug: String,
        #[arg(long)]
        as_slug: String,
    },
    /// Install the selected catalog version. Overwriting local changes is opt-in.
    Update {
        slug: String,
        #[arg(long)]
        overwrite: bool,
    },
    Dirs,
    RepoVersions,
    Pin {
        revision: String,
    },
    Unpin,
    /// Refresh catalog metadata without installing code.
    Sync,
}

#[derive(Clone, Debug, Subcommand)]
pub enum StackCmd {
    List {
        library: String,
    },
    Add {
        library: String,
        slug: String,
        #[arg(long, default_value = "{}")]
        inputs: String,
    },
    Remove {
        library: String,
        position: usize,
    },
    Set {
        library: String,
        position: usize,
        #[arg(action=clap::ArgAction::Set)]
        enabled: bool,
    },
    Input {
        library: String,
        position: usize,
        key: String,
        #[arg(allow_hyphen_values = true)]
        value: String,
    },
    Move {
        library: String,
        position: usize,
        destination: usize,
    },
}
fn output(value: Value) -> Result<CtlOutput> {
    Ok(CtlOutput {
        human: if let Some(s) = value.as_str() {
            s.to_owned()
        } else {
            serde_json::to_string_pretty(&value)?
        },
        json: value,
    })
}
fn position(steps: &[Value], n: usize) -> Result<usize> {
    ensure!(
        n > 0 && n <= steps.len(),
        "Use a one-based position within the stack"
    );
    Ok(n - 1)
}
fn change(steps: &mut Vec<Value>, command: StackCmd) -> Result<()> {
    match command {
        StackCmd::Add { slug, inputs, .. } => {
            let cfg: Value = serde_json::from_str(&inputs)?;
            ensure!(cfg.is_object(), "Inputs must be a JSON object");
            steps.push(json!({"id":slug,"enabled":true,"inputs":cfg}));
        }
        StackCmd::Remove { position: n, .. } => {
            steps.remove(position(steps, n)?);
        }
        StackCmd::Set {
            position: n,
            enabled,
            ..
        } => {
            let i = position(steps, n)?;
            steps[i]["enabled"] = json!(enabled);
        }
        StackCmd::Input {
            position: n,
            key,
            value,
            ..
        } => {
            let i = position(steps, n)?;
            steps[i]["inputs"][key] = serde_json::from_str(&value).unwrap_or(Value::String(value));
        }
        StackCmd::Move {
            position: n,
            destination,
            ..
        } => {
            let target = position(steps, destination)?;
            let step = steps.remove(position(steps, n)?);
            steps.insert(target, step);
        }
        StackCmd::List { .. } => bail!("Expected a stack change"),
    }
    Ok(())
}
pub async fn stack(client: &HelmCtlClient, command: StackCmd) -> Result<CtlOutput> {
    let lib = match &command {
        StackCmd::List { library }
        | StackCmd::Add { library, .. }
        | StackCmd::Remove { library, .. }
        | StackCmd::Set { library, .. }
        | StackCmd::Input { library, .. }
        | StackCmd::Move { library, .. } => library.clone(),
    };
    let path = ["api", "v1", "plugins", "stacks", &lib];
    let mut doc = client.request_json(Method::GET, &path, &[], None).await?;
    if matches!(command, StackCmd::List { .. }) {
        return output(doc);
    }
    ensure!(
        doc["requiresReplacement"] == false,
        "An independent Flow is assigned. Review and replace it in the stack editor first."
    );
    change(
        doc["steps"]
            .as_array_mut()
            .context("Invalid stack response")?,
        command,
    )?;
    output(
        client
            .request_json(
                Method::PUT,
                &path,
                &[],
                Some(json!({"steps":doc["steps"],"revision":doc["revision"]})),
            )
            .await?,
    )
}

pub async fn plugin(client: &HelmCtlClient, cmd: PluginCmd) -> Result<CtlOutput> {
    let root = ["api", "v1", "plugins"];
    let repo = ["api", "v1", "plugins", "repository"];
    let slug = match &cmd {
        PluginCmd::Dirs | PluginCmd::RepoVersions => {
            let data = client.request_json(Method::GET, &repo, &[], None).await?;
            return output(if matches!(cmd, PluginCmd::Dirs) {
                data["directories"].clone()
            } else {
                data
            });
        }
        PluginCmd::Pin { .. } | PluginCmd::Unpin | PluginCmd::Sync => {
            let body = match cmd {
                PluginCmd::Pin { revision } => json!({"pin":revision}),
                PluginCmd::Sync => json!({"refresh":true}),
                _ => json!({"pin":""}),
            };
            return output(
                client
                    .request_json(Method::POST, &repo, &[], Some(body))
                    .await?,
            );
        }
        PluginCmd::Update { slug, overwrite } => {
            return output(
                client
                    .request_json(
                        Method::POST,
                        &["api", "v1", "plugins", "registry", slug, "install"],
                        &[],
                        Some(json!({"overwrite":overwrite})),
                    )
                    .await?,
            )
        }
        PluginCmd::Search { query } => query,
        PluginCmd::Source { slug }
        | PluginCmd::Get { slug }
        | PluginCmd::Delete { slug }
        | PluginCmd::Save { slug, .. }
        | PluginCmd::CopyToLocal { slug, .. } => slug,
    };
    let local = client.request_json(Method::GET, &root, &[], None).await?;
    let entries = local
        .as_array()
        .context("Invalid installed plugin response")?;
    let found = entries
        .iter()
        .find(|p| p["slug"] == *slug || p["id"] == *slug);
    let remote = if found.is_none() || matches!(cmd, PluginCmd::Search { .. }) {
        client
            .request_json(
                Method::GET,
                &["api", "v1", "plugins", "registry"],
                &[],
                None,
            )
            .await?
    } else {
        json!([])
    };
    let registry = remote.as_array().context("Invalid catalog response")?;
    if let PluginCmd::Search { query } = cmd {
        let needle = query.to_lowercase();
        let mut results = Vec::new();
        for (origin, items) in [("installed", entries), ("registry", registry)] {
            for p in items {
                let record = json!({"origin":origin,"slug":p["slug"],"name":p["name"],"description":p["description"],"runtime":p["runtime"],"category":p["category"],"tags":p["tags"]});
                if record.to_string().to_lowercase().contains(&needle) {
                    results.push(record);
                }
            }
        }
        return output(json!(results));
    }
    let p = found
        .or_else(|| registry.iter().find(|p| p["slug"] == *slug))
        .context("Plugin not found")?;
    let script = p.get("scriptContent").unwrap_or(&p["script"]);
    let id = p["id"].as_str().unwrap_or_default();
    let path = ["api", "v1", "plugins", id];
    match cmd {
        PluginCmd::Get { .. } => output(p.clone()),
        PluginCmd::Source { .. } => output(script.clone()),
        PluginCmd::CopyToLocal { as_slug, .. } => {
            ensure!(
                p["runtime"] != "executable",
                "Copy the executable separately before registering a new entrypoint"
            );
            output(client.request_json(Method::POST,&root,&[],Some(json!({"slug":as_slug,"name":p["name"],"runtime":p["runtime"],"description":p["description"],"timeoutSecs":p["timeoutSecs"],"scriptContent":script,"enabled":false}))).await?)
        }
        PluginCmd::Save { file, .. } => {
            ensure!(
                !id.is_empty(),
                "Copy the registry plugin locally before editing"
            );
            let source = if file.as_os_str() == "-" {
                std::io::read_to_string(std::io::stdin())?
            } else {
                std::fs::read_to_string(file)?
            };
            ensure!(!source.trim().is_empty(), "Source must not be empty");
            output(
                client
                    .request_json(
                        Method::PATCH,
                        &path,
                        &[],
                        Some(json!({"scriptContent":source})),
                    )
                    .await?,
            )
        }
        PluginCmd::Delete { .. } => {
            ensure!(
                !id.is_empty(),
                "Only locally installed plugins can be deleted"
            );
            output(
                client
                    .request_json(Method::DELETE, &path, &[], None)
                    .await?,
            )
        }
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(cmd: &str) -> StackCmd {
        use clap::Parser;
        #[derive(Parser)]
        struct Args {
            #[command(subcommand)]
            action: StackCmd,
        }
        Args::parse_from(std::iter::once("plugin").chain(cmd.split_whitespace())).action
    }
    #[test]
    fn repeated_instances_are_addressed_by_position() {
        let mut steps = Vec::new();
        for cmd in [
            "add lib codec",
            "add lib codec",
            "input lib 2 codec hevc",
            "set lib 2 false",
            "move lib 2 1",
        ] {
            change(&mut steps, parse(cmd)).unwrap();
        }
        assert_eq!(steps[0]["inputs"]["codec"], "hevc");
        assert_eq!(steps[0]["enabled"], false);
        assert!(change(&mut steps, parse("remove lib 0")).is_err());
        change(&mut steps, parse("remove lib 1")).unwrap();
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0]["enabled"], true);
    }
}
