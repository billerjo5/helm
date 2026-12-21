use crate::ctl::{CtlOutput, HelmCtlClient};
use anyhow::{ensure, Context, Result};
use clap::Subcommand;
use reqwest::Method;
use serde_json::{json, Value};

pub fn output(json: Value) -> Result<CtlOutput> {
    Ok(CtlOutput {
        human: serde_json::to_string_pretty(&json)?,
        json,
    })
}

#[derive(Subcommand, Debug, Clone)]
pub enum StagedCmd {
    List {
        #[arg(long)]
        library: Option<String>,
        #[arg(long)]
        search: Option<String>,
    },
    Get {
        id: String,
    },
    /// Publish the verified cache output.
    Approve {
        id: String,
    },
    /// Discard the output and skip its source.
    Reject {
        id: String,
    },
    /// Decide on an explicit set of staged IDs.
    Verdict {
        #[arg(value_parser=["approve","reject","fail","reviewed","requeue_staged"])]
        action: String,
        #[arg(required = true)]
        ids: Vec<String>,
    },
}

async fn staged(client: &HelmCtlClient, id: &str) -> Result<Value> {
    let mut row = client
        .request_json(Method::GET, &["api", "v1", "files", id], &[], None)
        .await?;
    ensure!(
        row["status"] == "staged" && row["id"] == id,
        "{id} is not staged"
    );
    if let (Some(old), Some(new)) = (row["sizeBytes"].as_i64(), row["stagedSizeBytes"].as_i64()) {
        row["deltaBytes"] = json!(new - old);
        if old > 0 {
            row["outputPercent"] = json!(100.0 * new as f64 / old as f64);
        }
    }
    Ok(row)
}

pub async fn execute_staged(client: &HelmCtlClient, cmd: StagedCmd) -> Result<CtlOutput> {
    let (action, ids) = match cmd {
        StagedCmd::List { library, search } => {
            let mut query = vec![];
            if let Some(id) = library {
                query.push(("libraryId", id));
            }
            if let Some(q) = search {
                query.push(("search", q));
            }
            return output(
                client
                    .request_json(
                        Method::GET,
                        &["api", "v1", "staging", "selection"],
                        &query,
                        None,
                    )
                    .await?,
            );
        }
        StagedCmd::Get { id } => return output(staged(client, &id).await?),
        StagedCmd::Approve { id } => ("approve".into(), vec![id]),
        StagedCmd::Reject { id } => ("reject".into(), vec![id]),
        StagedCmd::Verdict { action, ids } => (action, ids),
    };
    let mut versions = std::collections::BTreeMap::new();
    for id in ids {
        let row = staged(client, &id).await?;
        let version = row["stagedAt"]
            .as_str()
            .context("Missing staging timestamp")?
            .to_owned();
        versions.insert(id, version);
    }
    let mut results = vec![];
    let ids = versions.keys().collect::<Vec<_>>();
    for batch in ids.chunks(200) {
        let times = batch
            .iter()
            .map(|id| (*id, &versions[*id]))
            .collect::<std::collections::BTreeMap<_, _>>();
        let response = client
            .request_json(
                Method::POST,
                &["api", "v1", "files", "bulk"],
                &[],
                Some(json!({"fileIds":batch,"expectedStagedAt":times,"action":action})),
            )
            .await
            .with_context(|| {
                format!(
                    "{} results confirmed. Refresh staging before retrying.",
                    results.len()
                )
            })?;
        results.extend_from_slice(
            response["results"]
                .as_array()
                .context("Missing verdict results")?,
        );
    }
    ensure!(
        results.len() == ids.len() && results.iter().all(|r| r["ok"] == true),
        "Some verdicts failed: {}",
        json!(results)
    );
    output(json!({"affected":results.len(),"results":results}))
}

#[derive(Subcommand, Debug, Clone)]
pub enum CacheCmd {
    List,
    /// Pass the exact token from cache list. Paths are never accepted.
    Delete {
        #[arg(id = "cache_token", value_name = "TOKEN")]
        token: String,
    },
    /// Preview unused entries by default. Use --apply to remove them.
    Clean {
        #[arg(long)]
        apply: bool,
    },
}
pub async fn execute_cache(client: &HelmCtlClient, cmd: CacheCmd) -> Result<CtlOutput> {
    let path = &["api", "v1", "system", "cache"];
    let tokens = match cmd {
        CacheCmd::Delete { token } => vec![token],
        other => {
            let entries = client.request_json(Method::GET, path, &[], None).await?;
            if matches!(other, CacheCmd::List) {
                return output(entries);
            }
            let eligible: Vec<_> = entries
                .as_array()
                .context("Invalid cache inventory")?
                .iter()
                .filter(|e| e["token"].is_string())
                .collect();
            if matches!(other, CacheCmd::Clean { apply: false }) {
                return output(json!(eligible));
            }
            eligible
                .into_iter()
                .filter_map(|e| e["token"].as_str().map(str::to_owned))
                .collect()
        }
    };
    let mut results = Vec::new();
    for batch in tokens.chunks(1000) {
        let response = client
            .request_json(Method::POST, path, &[], Some(json!({"tokens":batch})))
            .await?;
        results.extend_from_slice(
            response["results"]
                .as_array()
                .context("Invalid cleanup response")?,
        );
    }
    ensure!(
        results.iter().all(|r| r["ok"] == true),
        "Cache cleanup incomplete: {}",
        json!(results)
    );
    output(json!({"removed":results.len(),"results":results}))
}

#[derive(Subcommand, Debug, Clone)]
pub enum FileCmd {
    /// Set an editable field on a file.
    Set {
        id: String,
        #[arg(value_parser=["priority","queuePriority","status"])]
        field: String,
        #[arg(allow_hyphen_values = true)]
        value: String,
    },
    /// Remove the index entry only.
    Forget {
        id: String,
    },
    /// Permanently delete a quarantined file and its index record.
    Delete {
        id: String,
        #[arg(long, required = true)]
        confirm: bool,
    },
    Quarantine {
        id: String,
        #[arg(long)]
        reason: Option<String>,
    },
    Restore {
        id: String,
    },
    /// Rename or move within the same source root.
    Move {
        id: String,
        relative_path: String,
    },
    /// Download an indexed source without overwriting a local file.
    Download {
        id: String,
        destination: std::path::PathBuf,
    },
    Upload {
        library: String,
        source: std::path::PathBuf,
        #[arg(long, default_value_t = 0)]
        root: usize,
        #[arg(long)]
        subdir: Option<String>,
    },
}

pub async fn execute_file(client: &HelmCtlClient, cmd: FileCmd) -> Result<CtlOutput> {
    use tokio::io::AsyncWriteExt;
    match cmd {
        FileCmd::Set { id, field, value } => {
            if field == "status" {
                let action = match value.as_str() {
                    "queued" => "requeue",
                    "skipped" => "skip",
                    "hold" => "hold",
                    _ => anyhow::bail!("Use queued, skipped or hold"),
                };
                let result = client
                    .request_json(
                        Method::POST,
                        &["api", "v1", "files", "bulk"],
                        &[],
                        Some(json!({"fileIds":[id],"action":action})),
                    )
                    .await?;
                ensure!(result["affected"] == 1, "Status unchanged: {result}");
                output(result)
            } else {
                let priority = value.parse::<i32>()?;
                output(
                    client
                        .request_json(
                            Method::PATCH,
                            &["api", "v1", "files", &id, "priority"],
                            &[],
                            Some(json!({"priority":priority})),
                        )
                        .await?,
                )
            }
        }
        FileCmd::Forget { id } => output(
            client
                .request_json(Method::DELETE, &["api", "v1", "files", &id], &[], None)
                .await?,
        ),
        FileCmd::Delete { id, confirm } => {
            ensure!(confirm, "Use --confirm for permanent deletion");
            output(
                client
                    .request_json(
                        Method::DELETE,
                        &["api", "v1", "files", &id, "quarantine"],
                        &[],
                        None,
                    )
                    .await?,
            )
        }
        FileCmd::Quarantine { id, reason } => output(
            client
                .request_json(
                    Method::POST,
                    &["api", "v1", "files", &id, "quarantine"],
                    &[],
                    Some(json!({"reason":reason})),
                )
                .await?,
        ),
        FileCmd::Restore { id } => output(
            client
                .request_json(
                    Method::POST,
                    &["api", "v1", "files", &id, "quarantine", "restore"],
                    &[],
                    None,
                )
                .await?,
        ),
        FileCmd::Move { id, relative_path } => {
            let f = client
                .request_json(Method::GET, &["api", "v1", "files", &id], &[], None)
                .await?;
            output(client.request_json(Method::POST,&["api","v1","files",&id,"move"],&[],Some(json!({"relativePath":relative_path,"expectedUpdatedAt":f["updatedAt"]}))).await?)
        }
        FileCmd::Upload {
            library,
            source,
            root,
            subdir,
        } => {
            let name = source
                .file_name()
                .and_then(|v| v.to_str())
                .context("Invalid filename")?;
            let file = tokio::fs::File::open(&source).await?;
            let meta = file.metadata().await?;
            ensure!(meta.is_file(), "Upload requires a regular file");
            let mut query = vec![
                ("fileName", name.to_owned()),
                ("sourceRootIndex", root.to_string()),
            ];
            if let Some(subdir) = subdir {
                query.push(("subdir", subdir));
            }
            let response = client
                .transfer(
                    Method::POST,
                    &["api", "v1", "libraries", &library, "upload"],
                    &query,
                )?
                .header(reqwest::header::CONTENT_LENGTH, meta.len())
                .body(file)
                .send()
                .await?;
            ensure!(
                response.status().is_success(),
                "Upload failed: {}",
                response.text().await?
            );
            output(response.json().await?)
        }
        FileCmd::Download { id, destination } => {
            let parent = destination
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(std::path::Path::new("."));
            let tmp = tempfile::NamedTempFile::new_in(parent)?;
            let (file, path) = tmp.into_parts();
            let mut writer = tokio::fs::File::from_std(file);
            let mut response = client
                .transfer(Method::GET, &["api", "v1", "files", &id, "download"], &[])?
                .send()
                .await?;
            ensure!(
                response.status().is_success(),
                "Download failed: HTTP {}",
                response.status()
            );
            let expected = response.content_length().context("Missing download size")?;
            let mut bytes = 0;
            while let Some(chunk) = response.chunk().await? {
                writer.write_all(&chunk).await?;
                bytes += chunk.len() as u64;
            }
            ensure!(expected == bytes, "Incomplete download");
            writer.flush().await?;
            writer.sync_all().await?;
            drop(writer);
            path.persist_noclobber(&destination)?;
            output(json!({"destination":destination,"bytes":bytes}))
        }
    }
}
