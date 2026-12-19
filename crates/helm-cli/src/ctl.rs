mod library_basic;
mod local_media;
mod plugins;

use std::collections::HashSet;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use clap::{Args, Subcommand};
use helm_core::{AutomationRunRecord, DashboardSummary, Job, RoutingWaitingReason};
use serde_json::{json, Value};
use url::Url;

#[derive(Args, Debug, Clone)]
pub struct CtlArgs {
    /// Base URL of the Helm server (e.g. http://127.0.0.1:8484)
    #[arg(
        long,
        env = "HELM_SERVER_URL",
        default_value = "http://127.0.0.1:8484",
        global = true
    )]
    pub server: String,
    /// Optional API key (hlm_key_...) for authenticated Helm instances
    #[arg(long, env = "HELM_API_KEY", global = true)]
    pub api_key: Option<String>,
    /// Output raw JSON suitable for scripts and jq
    #[arg(long, global = true)]
    pub json: bool,
    #[command(subcommand)]
    pub action: CtlAction,
}

#[derive(Subcommand, Debug, Clone)]
pub enum CtlAction {
    /// Search, inspect and manage trusted plugins and repository revisions
    #[command(visible_alias = "plugins")]
    Plugin {
        #[command(subcommand)]
        cmd: plugins::PluginCmd,
    },
    /// Show server health, queue metrics, node status, and waiting reasons
    Status,
    /// Inspect committed storage history
    Stats {
        #[command(subcommand)]
        cmd: StatsCmd,
    },
    /// Inspect, scan, or configure basic processing rules for libraries
    #[command(visible_alias = "library")]
    Libraries {
        #[command(subcommand)]
        cmd: LibrariesCmd,
    },
    /// List, requeue, or adjust queue priority of scanned files
    #[command(alias = "file")]
    Files {
        #[command(subcommand)]
        cmd: FilesCmd,
    },
    /// Inspect, cancel, or wait for active transcode/health jobs
    Jobs {
        #[command(subcommand)]
        cmd: JobsCmd,
    },
    /// List or trigger automations
    Automations {
        #[command(subcommand)]
        cmd: AutomationsCmd,
    },
    /// List or create hot SQLite database backups
    Backups {
        #[command(subcommand)]
        cmd: BackupsCmd,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum StatsCmd {
    /// Show signed net savings and gross growth in bytes
    SpaceSaved {
        #[arg(long, default_value = "all", value_parser = ["7d", "30d", "90d", "all"])]
        range: String,
        /// Library ID
        #[arg(long)]
        library: Option<String>,
        /// Producing node ID
        #[arg(long)]
        node: Option<String>,
        #[arg(long, value_parser = ["cpu", "gpu"])]
        worker_type: Option<String>,
        /// Include daily totals by library, node and publication kind
        #[arg(long)]
        full: bool,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum LibrariesCmd {
    /// Edit the ordered stack for a library. Positions start at 1.
    Plugin {
        #[command(subcommand)]
        cmd: plugins::StackCmd,
    },
    /// List configured libraries
    List,
    /// Trigger an immediate scan of a library by ID
    Scan {
        /// Library ID
        id: String,
        /// Force a full re-probe of unchanged files
        #[arg(long)]
        fresh: bool,
    },
    /// Inspect or update basic processing settings (encoder, container, arguments, bounds, audio policy)
    Basic {
        #[command(subcommand)]
        cmd: library_basic::LibraryBasicCmd,
    },
    /// Inspect or edit basic-mode video/audio codec rules
    Codec {
        #[command(subcommand)]
        cmd: library_basic::LibraryCodecCmd,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum FilesCmd {
    /// Probe a local path, or a relative path under a server library
    Probe {
        path: std::path::PathBuf,
        #[arg(long)]
        library: Option<String>,
        /// Zero-based source folder in the selected library
        #[arg(long, requires = "library")]
        source_index: Option<usize>,
    },
    /// Refresh Matroska statistics in a new local copy. Never overwrite either file.
    RefreshTracks {
        path: std::path::PathBuf,
        #[arg(long)]
        output: std::path::PathBuf,
    },
    /// List scanned media files
    List {
        #[arg(long)]
        library: Option<String>,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        search: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: u32,
    },
    /// Requeue a file by ID
    Requeue { id: String },
    /// Set per-file queue priority (-1000..=1000)
    Priority {
        id: String,
        #[arg(allow_hyphen_values = true)]
        priority: i32,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum JobsCmd {
    /// List recent or active jobs
    List {
        #[arg(long)]
        status: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: u32,
    },
    /// Search retained filenames, errors, commands and log lines
    Search {
        /// Literal text, ASCII case insensitive
        query: String,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        library: Option<String>,
        #[arg(long)]
        job_type: Option<String>,
        /// Maximum matching jobs per page
        #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u32).range(1..=200))]
        limit: u32,
        /// Continue the same query with a previous response's nextCursor
        #[arg(long, allow_hyphen_values = true)]
        cursor: Option<String>,
    },
    /// Cancel a running or queued job by ID
    Cancel { id: String },
    /// Block until all queued/running jobs and queued/processing files complete
    Wait {
        /// Maximum seconds to wait before returning a timeout error (0 = wait indefinitely)
        #[arg(long, default_value_t = 0)]
        timeout: u64,
        /// Poll interval in seconds
        #[arg(long, default_value_t = 2)]
        poll: u64,
        /// Do not fail with non-zero exit code if jobs ended in error while waiting
        #[arg(long)]
        ignore_errors: bool,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum AutomationsCmd {
    /// List configured automations
    List,
    /// Trigger an automation immediately by ID
    Run { id: String },
}

#[derive(Subcommand, Debug, Clone)]
pub enum BackupsCmd {
    /// List stored database backups
    List,
    /// Create a hot VACUUM INTO database backup now
    Create,
}

pub struct HelmCtlClient {
    base: Url,
    api_key: Option<String>,
    http: reqwest::Client,
}

impl HelmCtlClient {
    pub fn new(server: &str, api_key: Option<String>) -> Result<Self> {
        let trimmed = server.trim().trim_end_matches('/');
        let base = Url::parse(trimmed)
            .with_context(|| format!("Invalid Helm server URL '{server}'"))?;
        if !matches!(base.scheme(), "http" | "https") || base.host_str().is_none() {
            return Err(anyhow!("Helm server URL must use http:// or https://"));
        }
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self {
            base,
            api_key: api_key.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            http,
        })
    }

    fn endpoint(&self, segments: &[&str], query: &[(&str, String)]) -> Result<Url> {
        let mut url = self.base.clone();
        {
            let mut segs = url
                .path_segments_mut()
                .map_err(|_| anyhow!("Invalid base URL for path segments"))?;
            segs.pop_if_empty();
            for s in segments {
                segs.push(s);
            }
        }
        if !query.is_empty() {
            let mut qp = url.query_pairs_mut();
            for (k, v) in query {
                qp.append_pair(k, v);
            }
        }
        Ok(url)
    }

    pub(crate) async fn request_json(
        &self,
        method: reqwest::Method,
        segments: &[&str],
        query: &[(&str, String)],
        body: Option<Value>,
    ) -> Result<Value> {
        let url = self.endpoint(segments, query)?;
        let mut req = self.http.request(method, url.clone());
        if segments == ["api", "v1", "jobs", "search-logs"] {
            // The server can finish a large individual report before paging.
            req = req.timeout(Duration::from_secs(300));
        }
        if let Some(key) = &self.api_key {
            req = req.header("X-API-Key", key);
        }
        if let Some(b) = body {
            req = req.json(&b);
        }
        let resp = req
            .send()
            .await
            .with_context(|| format!("Request to {} failed", url))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            let detail = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
                .unwrap_or_else(|| text.trim().to_string());
            return Err(anyhow!("HTTP {} from {}: {}", status.as_u16(), url.path(), detail));
        }
        if text.trim().is_empty() {
            return Ok(json!({ "ok": true }));
        }
        serde_json::from_str(&text)
            .with_context(|| format!("Invalid JSON response from {}", url.path()))
    }
}

pub async fn run_ctl(args: CtlArgs) -> Result<()> {
    let out = execute_ctl(args.clone()).await?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&out.json)?);
    } else {
        println!("{}", out.human);
    }
    Ok(())
}

pub struct CtlOutput {
    pub json: Value,
    pub human: String,
}

pub async fn execute_ctl(args: CtlArgs) -> Result<CtlOutput> {
    let client = HelmCtlClient::new(&args.server, args.api_key)?;

    match args.action {
        CtlAction::Plugin { cmd } => plugins::plugin(&client, cmd).await,
        CtlAction::Stats {
            cmd:
                StatsCmd::SpaceSaved {
                    range,
                    library,
                    node,
                    worker_type,
                    full,
                },
        } => {
            let mut query = vec![("range", range)];
            for (key, value) in [
                ("libraryId", library),
                ("nodeId", node),
                ("workerType", worker_type),
            ] {
                if let Some(value) = value {
                    query.push((key, value));
                }
            }
            let mut res = client
                .request_json(
                    reqwest::Method::GET,
                    &["api", "v1", "stats", "space-saved"],
                    &query,
                    None,
                )
                .await?;
            let mut lines = vec![format!(
                "Net saved {} B · Reclaimed {} B · Growth {} B · {} changes",
                res["spaceSavedBytes"], res["reclaimedBytes"], res["growthBytes"], res["changes"]
            )];
            if full {
                lines.push("Date        Library   Node   Kind   Net bytes".into());
                for row in res["history"]
                    .as_array()
                    .context("Missing storage history")?
                {
                    lines.push(format!(
                        "{}  {}  {}  {}  {}",
                        row["date"].as_str().unwrap_or("-"),
                        row["libraryId"].as_str().unwrap_or("-"),
                        row["nodeId"].as_str().unwrap_or("-"),
                        row["kind"].as_str().unwrap_or("-"),
                        row["spaceSavedBytes"]
                    ));
                }
            } else if let Some(obj) = res.as_object_mut() {
                obj.remove("history");
            }
            Ok(CtlOutput {
                json: res,
                human: lines.join("\n"),
            })
        }
        CtlAction::Status => {
            let health = client
                .request_json(reqwest::Method::GET, &["health"], &[], None)
                .await?;
            let dashboard_raw = client
                .request_json(reqwest::Method::GET, &["api", "v1", "dashboard"], &[], None)
                .await?;
            let dashboard: DashboardSummary = serde_json::from_value(dashboard_raw.clone())
                .context("Failed to decode DashboardSummary from /api/v1/dashboard")?;
            let waiting = client
                .request_json(
                    reqwest::Method::GET,
                    &["api", "v1", "system", "waiting-reasons"],
                    &[],
                    None,
                )
                .await
                .unwrap_or_else(|_| json!([]));

            let version = health
                .get("version")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");

            let mut lines = vec![
                format!("Helm Server {} ({})", version, args.server),
                format!("  Online Nodes : {}", dashboard.online_nodes),
                format!("  Active Jobs  : {}", dashboard.active_jobs.len()),
                format!(
                    "  Files        : {} queued transcode · {} queued health · {} processing · {} staged · {} error",
                    dashboard.queued_transcode,
                    dashboard.health_queued,
                    dashboard.processing,
                    dashboard.staged,
                    dashboard.transcode_errors + dashboard.health_errors
                ),
            ];
            let waiting_reasons: Vec<RoutingWaitingReason> =
                serde_json::from_value(waiting.clone()).unwrap_or_default();
            if !waiting_reasons.is_empty() {
                lines.push("  Waiting      :".to_string());
                for w in &waiting_reasons {
                    lines.push(format!("    - {} ({})", w.reason, w.queued_count));
                }
            }
            Ok(CtlOutput {
                json: json!({
                    "health": health,
                    "dashboard": dashboard_raw,
                    "waitingReasons": waiting,
                }),
                human: lines.join("\n"),
            })
        }
        CtlAction::Libraries { cmd } => match cmd {
            LibrariesCmd::Plugin { cmd } => plugins::stack(&client, cmd).await,
            LibrariesCmd::List => {
                let libs = client
                    .request_json(reqwest::Method::GET, &["api", "v1", "libraries"], &[], None)
                    .await?;
                let mut lines = Vec::new();
                if let Some(arr) = libs.as_array() {
                    if arr.is_empty() {
                        lines.push("No libraries configured.".to_string());
                    } else {
                        for l in arr {
                            let id = l.get("id").and_then(|v| v.as_str()).unwrap_or("");
                            let name = l.get("name").and_then(|v| v.as_str()).unwrap_or("");
                            let paused = l
                                .get("paused")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
                            let prio = l.get("priority").and_then(|v| v.as_i64()).unwrap_or(0);
                            lines.push(format!(
                                "{id}  {name}  (priority={prio}, {})",
                                if paused { "paused" } else { "active" }
                            ));
                        }
                    }
                }
                Ok(CtlOutput {
                    json: libs,
                    human: lines.join("\n"),
                })
            }
            LibrariesCmd::Scan { id, fresh } => {
                let res = client
                    .request_json(
                        reqwest::Method::POST,
                        &["api", "v1", "libraries", &id, "scan"],
                        &[],
                        Some(json!({ "fresh": fresh })),
                    )
                    .await?;
                let added = res.get("added").and_then(|v| v.as_u64()).unwrap_or(0);
                let updated = res.get("updated").and_then(|v| v.as_u64()).unwrap_or(0);
                let removed = res.get("removed").and_then(|v| v.as_u64()).unwrap_or(0);
                Ok(CtlOutput {
                    json: res,
                    human: format!(
                        "Scan complete for {id}: +{added} added, ~{updated} updated, -{removed} removed"
                    ),
                })
            }
            LibrariesCmd::Basic { cmd } => library_basic::run_library_basic(&client, cmd).await,
            LibrariesCmd::Codec { cmd } => library_basic::run_library_codec(&client, cmd).await,
        },
        CtlAction::Files { cmd } => match cmd {
            FilesCmd::Probe { path, library, source_index } => {
                let Some(id) = library else {
                    return local_media::inspect(path, None).await;
                };
                let relative = path.to_str().context("Library paths must be UTF-8")?;
                let result = client.request_json(
                    reqwest::Method::POST, &["api", "v1", "libraries", &id, "probe"], &[],
                    Some(json!({"sourceIndex":source_index.unwrap_or(0),"relativePath":relative})),
                ).await?;
                let probe = &result["probe"];
                let human = format!("{} · {} · {} streams", relative,
                    probe["container"].as_str().unwrap_or("unknown"),
                    probe["rawJson"]["streams"].as_array().map_or(0, Vec::len));
                Ok(CtlOutput { json: result, human })
            }
            FilesCmd::RefreshTracks { path, output } => local_media::inspect(path, Some(output)).await,
            FilesCmd::List {
                library,
                status,
                search,
                limit,
            } => {
                let mut query = vec![("limit", limit.clamp(1, 500).to_string())];
                if let Some(l) = library {
                    query.push(("libraryId", l));
                }
                if let Some(s) = status {
                    query.push(("status", s));
                }
                if let Some(q) = search {
                    query.push(("search", q));
                }
                let res = client
                    .request_json(reqwest::Method::GET, &["api", "v1", "files"], &query, None)
                    .await?;
                let total = res.get("total").and_then(|v| v.as_i64()).unwrap_or(0);
                let mut lines = vec![format!("Files ({total} total):")];
                if let Some(items) = res.get("items").and_then(|v| v.as_array()) {
                    for f in items {
                        let id = f.get("id").and_then(|v| v.as_str()).unwrap_or("");
                        let name = f.get("fileName").and_then(|v| v.as_str()).unwrap_or("");
                        let st = f.get("status").and_then(|v| v.as_str()).unwrap_or("");
                        let prio = f
                            .get("queuePriority")
                            .and_then(|v| v.as_i64())
                            .unwrap_or(0);
                        lines.push(format!("  {id}  [{st}]  P{prio:+}  {name}"));
                    }
                }
                Ok(CtlOutput {
                    json: res,
                    human: lines.join("\n"),
                })
            }
            FilesCmd::Requeue { id } => {
                let res = client
                    .request_json(
                        reqwest::Method::POST,
                        &["api", "v1", "files", &id, "requeue"],
                        &[],
                        None,
                    )
                    .await?;
                Ok(CtlOutput {
                    json: res,
                    human: format!("Requeued file {id}"),
                })
            }
            FilesCmd::Priority { id, priority } => {
                if !(-1000..=1000).contains(&priority) {
                    return Err(anyhow!("Priority must be between -1000 and 1000"));
                }
                let res = client
                    .request_json(
                        reqwest::Method::PATCH,
                        &["api", "v1", "files", &id, "priority"],
                        &[],
                        Some(json!({ "priority": priority })),
                    )
                    .await?;
                Ok(CtlOutput {
                    json: res,
                    human: format!("Updated queue priority for {id} to {priority}"),
                })
            }
        },
        CtlAction::Jobs { cmd } => match cmd {
            JobsCmd::Search {
                query,
                status,
                library,
                job_type,
                limit,
                cursor,
            } => {
                let mut params = vec![("q", query), ("limit", limit.to_string())];
                for (key, value) in [
                    ("status", status),
                    ("libraryId", library),
                    ("jobType", job_type),
                    ("cursor", cursor),
                ] {
                    if let Some(value) = value {
                        params.push((key, value));
                    }
                }
                let json = client
                    .request_json(
                        reqwest::Method::GET,
                        &["api", "v1", "jobs", "search-logs"],
                        &params,
                        None,
                    )
                    .await?;
                let page: helm_core::JobLogSearchResponse = serde_json::from_value(json.clone())?;
                let mut lines = vec![format!(
                    "{} matching jobs out of {} searched on this page",
                    page.results.len(),
                    page.scanned_jobs
                )];
                for hit in page.results {
                    lines.push(format!(
                        "{}  {}  ({} matches)",
                        hit.job.id,
                        hit.job.file_name.escape_debug(),
                        hit.total_matches_in_job
                    ));
                    for snippet in hit.matched_lines {
                        let label = if snippet.line_number > 0 {
                            format!("L{}  ", snippet.line_number)
                        } else {
                            String::new()
                        };
                        lines.push(format!("  {label}{}", snippet.text.escape_debug()));
                    }
                }
                if page.incomplete_jobs > 0 {
                    lines.push(format!(
                        "Incomplete search. Could not fully read {} reports.",
                        page.incomplete_jobs
                    ));
                } else if !page.complete && page.next_cursor.is_none() {
                    lines.push("Search coverage is unknown on this server.".into());
                }
                if let Some(next) = page.next_cursor {
                    lines.push(format!("More jobs remain. Repeat with --cursor {next}"));
                }
                Ok(CtlOutput {
                    json,
                    human: lines.join("\n"),
                })
            }
            JobsCmd::List { status, limit } => {
                let mut query = vec![("limit", limit.clamp(1, 500).to_string())];
                if let Some(s) = status {
                    query.push(("status", s));
                }
                let res = client
                    .request_json(reqwest::Method::GET, &["api", "v1", "jobs"], &query, None)
                    .await?;
                let mut lines = Vec::new();
                if let Some(arr) = res.as_array() {
                    if arr.is_empty() {
                        lines.push("No matching jobs.".to_string());
                    } else {
                        for j in arr {
                            let id = j.get("id").and_then(|v| v.as_str()).unwrap_or("");
                            let st = j.get("status").and_then(|v| v.as_str()).unwrap_or("");
                            let job_type = j
                                .get("jobType")
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let pct = j
                                .get("progressPct")
                                .and_then(|v| v.as_f64())
                                .unwrap_or(0.0);
                            lines.push(format!("{id}  [{st}]  {job_type}  {pct:.1}%"));
                        }
                    }
                }
                Ok(CtlOutput {
                    json: res,
                    human: lines.join("\n"),
                })
            }
            JobsCmd::Cancel { id } => {
                let res = client
                    .request_json(
                        reqwest::Method::POST,
                        &["api", "v1", "jobs", &id, "cancel"],
                        &[],
                        None,
                    )
                    .await?;
                Ok(CtlOutput {
                    json: res,
                    human: format!("Cancellation requested for job {id}"),
                })
            }
            JobsCmd::Wait {
                timeout,
                poll,
                ignore_errors,
            } => {
                let started = Instant::now();
                let poll_dur = Duration::from_secs(poll.clamp(1, 60));
                let failed_query = vec![
                    ("status", "failed".to_string()),
                    ("limit", "500".to_string()),
                ];
                let auto_runs_query = vec![("limit", "200".to_string())];
                let baseline_failed_raw = client
                    .request_json(
                        reqwest::Method::GET,
                        &["api", "v1", "jobs"],
                        &failed_query,
                        None,
                    )
                    .await
                    .context("Failed to fetch baseline failed jobs from /api/v1/jobs")?;
                let baseline_failed: Vec<Job> = serde_json::from_value(baseline_failed_raw)
                    .context("Failed to decode failed jobs from /api/v1/jobs")?;
                let baseline_saturated = baseline_failed.len() >= 500;
                let baseline_newest_ts = baseline_failed
                    .first()
                    .and_then(|j| j.finished_at.clone().or_else(|| Some(j.started_at.clone())));
                let baseline_failed_ids: HashSet<String> =
                    baseline_failed.into_iter().map(|j| j.id).collect();

                loop {
                    let dash_raw = client
                        .request_json(
                            reqwest::Method::GET,
                            &["api", "v1", "dashboard"],
                            &[],
                            None,
                        )
                        .await?;
                    let dash: DashboardSummary = serde_json::from_value(dash_raw.clone())
                        .context("Failed to decode DashboardSummary from /api/v1/dashboard")?;
                    let handoffs_raw = client
                        .request_json(reqwest::Method::GET, &["api", "v1", "handoffs"], &[], None)
                        .await
                        .context("Failed to query active handoffs from /api/v1/handoffs")?;
                    let active_handoffs = handoffs_raw
                        .as_array()
                        .ok_or_else(|| anyhow!("Unexpected non-array response from /api/v1/handoffs"))?
                        .len();
                    let auto_runs_raw = client
                        .request_json(
                            reqwest::Method::GET,
                            &["api", "v1", "automation-runs"],
                            &auto_runs_query,
                            None,
                        )
                        .await
                        .context("Failed to query automation runs from /api/v1/automation-runs")?;
                    let auto_runs: Vec<AutomationRunRecord> =
                        serde_json::from_value(auto_runs_raw)
                            .context("Failed to decode AutomationRunRecord list")?;
                    let running_automations = auto_runs
                        .iter()
                        .filter(|r| r.status == "running")
                        .count();

                    let active_jobs = dash.active_jobs.len();
                    let queued_transcode = dash.queued_transcode;
                    let queued_health = dash.health_queued;
                    let processing = dash.processing;

                    if active_jobs == 0
                        && queued_transcode == 0
                        && queued_health == 0
                        && processing == 0
                        && active_handoffs == 0
                        && running_automations == 0
                    {
                        let current_failed_raw = client
                            .request_json(
                                reqwest::Method::GET,
                                &["api", "v1", "jobs"],
                                &failed_query,
                                None,
                            )
                            .await
                            .context("Failed to fetch failed jobs from /api/v1/jobs")?;
                        let current_failed: Vec<Job> = serde_json::from_value(current_failed_raw)
                            .context("Failed to decode failed jobs from /api/v1/jobs")?;
                        let new_errors = current_failed
                            .iter()
                            .filter(|j| {
                                if baseline_failed_ids.contains(&j.id) {
                                    return false;
                                }
                                if baseline_saturated {
                                    if let Some(ref floor_ts) = baseline_newest_ts {
                                        let job_ts = j
                                            .finished_at
                                            .as_deref()
                                            .unwrap_or(j.started_at.as_str());
                                        return job_ts >= floor_ts.as_str();
                                    }
                                }
                                true
                            })
                            .count();
                        let elapsed = started.elapsed().as_secs();
                        if new_errors > 0 && !ignore_errors {
                            return Err(anyhow!(
                                "Queue drained after {elapsed}s with {new_errors} newly failed job(s)"
                            ));
                        }
                        return Ok(CtlOutput {
                            json: json!({
                                "drained": true,
                                "elapsedSecs": elapsed,
                                "newErrors": new_errors,
                                "dashboard": dash_raw,
                            }),
                            human: format!(
                                "Queue drained in {elapsed}s (0 active jobs, {new_errors} new errors)"
                            ),
                        });
                    }

                    if timeout > 0 && started.elapsed() >= Duration::from_secs(timeout) {
                        return Err(anyhow!(
                            "Timed out after {}s waiting for queue to drain (activeJobs={active_jobs}, queuedTranscode={queued_transcode}, queuedHealth={queued_health}, processing={processing}, activeHandoffs={active_handoffs}, runningAutomations={running_automations})",
                            timeout
                        ));
                    }
                    tokio::time::sleep(poll_dur).await;
                }
            }
        },
        CtlAction::Automations { cmd } => match cmd {
            AutomationsCmd::List => {
                let res = client
                    .request_json(
                        reqwest::Method::GET,
                        &["api", "v1", "automations"],
                        &[],
                        None,
                    )
                    .await?;
                let mut lines = Vec::new();
                if let Some(arr) = res.as_array() {
                    if arr.is_empty() {
                        lines.push("No automations configured.".to_string());
                    } else {
                        for a in arr {
                            let id = a.get("id").and_then(|v| v.as_str()).unwrap_or("");
                            let name = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
                            let enabled = a
                                .get("enabled")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
                            lines.push(format!(
                                "{id}  {name}  ({})",
                                if enabled { "enabled" } else { "disabled" }
                            ));
                        }
                    }
                }
                Ok(CtlOutput {
                    json: res,
                    human: lines.join("\n"),
                })
            }
            AutomationsCmd::Run { id } => {
                let res = client
                    .request_json(
                        reqwest::Method::POST,
                        &["api", "v1", "automations", &id, "run"],
                        &[],
                        None,
                    )
                    .await?;
                Ok(CtlOutput {
                    json: res,
                    human: format!("Triggered automation {id}"),
                })
            }
        },
        CtlAction::Backups { cmd } => match cmd {
            BackupsCmd::List => {
                let res = client
                    .request_json(
                        reqwest::Method::GET,
                        &["api", "v1", "system", "backups"],
                        &[],
                        None,
                    )
                    .await?;
                let mut lines = Vec::new();
                if let Some(arr) = res.as_array() {
                    if arr.is_empty() {
                        lines.push("No backups found.".to_string());
                    } else {
                        for b in arr {
                            let name = b.get("name").and_then(|v| v.as_str()).unwrap_or("");
                            let sz = b.get("sizeBytes").and_then(|v| v.as_u64()).unwrap_or(0);
                            let kind = b.get("kind").and_then(|v| v.as_str()).unwrap_or("manual");
                            lines.push(format!("{name}  [{kind}]  {sz} bytes"));
                        }
                    }
                }
                Ok(CtlOutput {
                    json: res,
                    human: lines.join("\n"),
                })
            }
            BackupsCmd::Create => {
                let res = client
                    .request_json(
                        reqwest::Method::POST,
                        &["api", "v1", "system", "backup"],
                        &[],
                        None,
                    )
                    .await?;
                let name = res
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("backup")
                    .to_string();
                Ok(CtlOutput {
                    json: res,
                    human: format!("Created hot database backup: {name}"),
                })
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use helm_core::{ApiKeyScope, CreateApiKeyRequest};
    use helm_db::Database;
    use helm_server::auth::LoginRateLimiter;
    use helm_server::oidc::OidcStateStore;
    use helm_server::scanner::FolderWatchManager;
    use helm_server::{build_router, AppState, BackupCoordinator};
    use helm_worker::WorkerManager;
    use tokio::sync::broadcast;

    use super::*;

    #[tokio::test]
    async fn ctl_commands_work_end_to_end_with_scoped_api_key() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::connect(&tmp.path().join("helm.db")).await.unwrap();

        // Enable auth with an initial admin user + admin API key
        let pw_hash = helm_server::auth::hash_password("CliTestPassword123!".into())
            .await
            .unwrap();
        let admin = db
            .create_initial_admin_user("cliadmin", &pw_hash)
            .await
            .unwrap()
            .expect("admin user");
        let created_key = db
            .create_api_key(
                CreateApiKeyRequest {
                    name: "ctl-admin".into(),
                    scope: ApiKeyScope::Admin,
                    expires_in_days: None,
                },
                Some(&admin.id),
            )
            .await
            .unwrap();

        let (events_tx, _) = broadcast::channel(64);
        let workers = WorkerManager::new(
            db.clone(),
            events_tx.clone(),
            tmp.path().to_path_buf(),
            "test-ctl".into(),
        )
        .await
        .unwrap();
        let watchers = FolderWatchManager::new(
            db.clone(),
            events_tx.clone(),
            Arc::new(|| {}),
            workers.clone(),
        );
        let state = AppState {
            db: db.clone(),
            workers,
            watchers,
            events: events_tx,
            data_dir: tmp.path().to_path_buf(),
            web_dir: None,
            started_at: Instant::now(),
            version: "test-ctl".into(),
            login_limiter: LoginRateLimiter::default(),
            backups: BackupCoordinator::default(),
            oidc_states: OidcStateStore::default(),
        };
        let app = build_router(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let server_task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        // Without API key -> 401 on protected endpoint
        let unauth = execute_ctl(CtlArgs {
            server: base.clone(),
            api_key: None,
            json: true,
            action: CtlAction::Libraries {
                cmd: LibrariesCmd::List,
            },
        })
        .await;
        assert!(unauth.is_err(), "unauthenticated ctl call must fail when auth is enabled");

        let search = |api_key| CtlArgs {
            server: base.clone(),
            api_key,
            json: true,
            action: CtlAction::Jobs {
                cmd: JobsCmd::Search {
                    query: "encode error & detail".into(),
                    status: None,
                    library: None,
                    job_type: None,
                    limit: 1,
                    cursor: None,
                },
            },
        };
        let err = execute_ctl(search(None)).await.err().unwrap();
        assert!(err.to_string().contains("401"));
        let read_key = db
            .create_api_key(
                CreateApiKeyRequest {
                    name: "reports".into(),
                    scope: ApiKeyScope::Read,
                    expires_in_days: None,
                },
                Some(&admin.id),
            )
            .await
            .unwrap();
        let out = execute_ctl(search(Some(read_key.api_key))).await.unwrap();
        assert_eq!(out.json["complete"], true);
        assert_eq!(out.json["query"], "encode error & detail");
        assert!(out.human.contains("0 matching jobs"));

        // With Admin API key -> status, libraries, backups create/list, jobs wait all succeed
        let status = execute_ctl(CtlArgs {
            server: base.clone(),
            api_key: Some(created_key.api_key.clone()),
            json: true,
            action: CtlAction::Status,
        })
        .await
        .unwrap();
        assert_eq!(status.json["health"]["version"], "test-ctl");

        let wait_out = execute_ctl(CtlArgs {
            server: base.clone(),
            api_key: Some(created_key.api_key.clone()),
            json: true,
            action: CtlAction::Jobs {
                cmd: JobsCmd::Wait {
                    timeout: 5,
                    poll: 1,
                    ignore_errors: false,
                },
            },
        })
        .await
        .unwrap();
        assert_eq!(wait_out.json["drained"], true);

        let b_create = execute_ctl(CtlArgs {
            server: base.clone(),
            api_key: Some(created_key.api_key.clone()),
            json: false,
            action: CtlAction::Backups {
                cmd: BackupsCmd::Create,
            },
        })
        .await
        .unwrap();
        assert!(b_create.human.contains("Created hot database backup"));

        let b_list = execute_ctl(CtlArgs {
            server: base.clone(),
            api_key: Some(created_key.api_key.clone()),
            json: true,
            action: CtlAction::Backups {
                cmd: BackupsCmd::List,
            },
        })
        .await
        .unwrap();
        assert_eq!(b_list.json.as_array().unwrap().len(), 1);

        // Regression test (Astra #20): when a queued file exists, `jobs wait --timeout 1`
        // MUST NOT report drained immediately — it must time out with non-zero error.
        let lib_dir = tmp.path().join("media");
        let cache_dir = tmp.path().join("cache");
        std::fs::create_dir_all(&lib_dir).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();
        let lib_req: helm_core::CreateLibraryRequest = serde_json::from_value(json!({
            "name": "CLI Busy Lib",
            "sourcePaths": [lib_dir.to_string_lossy()],
            "cacheDir": cache_dir.to_string_lossy(),
            "folderWatch": false,
            "scanOnStart": false,
            "paused": true,
            "stagingMode": true
        }))
        .unwrap();
        let lib = db.create_library(lib_req).await.unwrap();
        let unindexed = lib_dir.join("sample.mkv");
        assert!(tokio::process::Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i", "sine=duration=0.2", "-c:a", "aac"])
            .arg(&unindexed).status().await.unwrap().success());
        let probe = execute_ctl(CtlArgs {
            server: base.clone(),
            api_key: Some(created_key.api_key.clone()),
            json: true,
            action: CtlAction::Files {
                cmd: FilesCmd::Probe {
                    path: "sample.mkv".into(), library: Some(lib.id.clone()), source_index: None,
                },
            },
        }).await.unwrap();
        assert_eq!(probe.json["probe"]["audioCodecs"][0], "aac");
        let fpath = lib_dir.join("busy.mkv");
        std::fs::write(&fpath, b"busy").unwrap();
        let (busy_file, _) = db.upsert_scanned_file(helm_db::UpsertScannedFile {
            library_id: lib.id.clone(),
            abs_path: fpath.to_string_lossy().into_owned(),
            relative_path: "busy.mkv".into(),
            file_name: "busy.mkv".into(),
            extension: "mkv".into(),
            size_bytes: 4,
            mtime_ms: 1000,
            initial_status: helm_core::FileStatus::Queued,
            initial_health_status: helm_core::HealthStatus::Unscanned,
            container: Some("matroska".into()),
            video_codec: Some("h264".into()),
            video_width: Some(1920),
            video_height: Some(1080),
            video_bit_depth: Some(8),
            hdr_format: None,
            audio_codecs: vec!["aac".into()],
            subtitle_codecs: vec![],
            duration_secs: Some(10.0),
            bitrate_bps: Some(1000),
            probe_json: None,
        })
        .await
        .unwrap();

        let busy_wait = execute_ctl(CtlArgs {
            server: base.clone(),
            api_key: Some(created_key.api_key.clone()),
            json: true,
            action: CtlAction::Jobs {
                cmd: JobsCmd::Wait {
                    timeout: 1,
                    poll: 1,
                    ignore_errors: false,
                },
            },
        })
        .await;
        assert!(
            busy_wait.is_err(),
            "jobs wait must not report drained when queued_transcode > 0"
        );

        // Mark queued file completed, then test Greptile R1 regressions:
        // - Thread #8: running automation run must prevent `jobs wait` from draining early
        // - Thread #9: newly failed job ID must fail `jobs wait` even when net file error delta is 0
        // - Thread #10: `jobs list` renders real `jobType` (not empty `kind`)
        let busy_file_id = busy_file.id.clone();
        let make_failed_job = |id: &str, file_id: &str, lib_id: &str, ts: &str| Job {
            id: id.into(),
            file_id: file_id.into(),
            library_id: lib_id.into(),
            file_name: "busy.mkv".into(),
            job_type: helm_core::JobType::Transcode,
            engine: helm_core::MediaEngine::Ffmpeg,
            node_id: "embedded".into(),
            worker_slot: "cpu-0".into(),
            status: helm_core::JobStatus::Failed,
            priority: 0,
            progress_pct: 50.0,
            fps: 0.0,
            speed: 0.0,
            eta_secs: None,
            current_step: "Failed".into(),
            input_size_bytes: 4,
            output_size_bytes: None,
            command_preview: None,
            started_at: ts.into(),
            finished_at: Some(ts.into()),
            report_path: None,
            error_summary: Some("failure".into()),
            quality_metrics: None,
        };
        db.update_file_status(&busy_file_id, helm_core::FileStatus::Error, Some("old failure"))
            .await
            .unwrap();
        db.insert_job(&make_failed_job(
            "job-old-fail",
            &busy_file_id,
            &lib.id,
            "2026-12-14T20:00:00Z",
        ))
        .await
        .unwrap();

        let jobs_out = execute_ctl(CtlArgs {
            server: base.clone(),
            api_key: Some(created_key.api_key.clone()),
            json: false,
            action: CtlAction::Jobs {
                cmd: JobsCmd::List {
                    status: Some("failed".into()),
                    limit: 10,
                },
            },
        })
        .await
        .unwrap();
        assert!(
            jobs_out.human.contains("transcode"),
            "jobs list must render jobType, got: {}",
            jobs_out.human
        );

        let sync_auto = db
            .create_automation(helm_core::CreateAutomationRequest {
                name: "Sync Hold".into(),
                enabled: true,
                trigger_type: "manual".into(),
                trigger_config: json!({}),
                action_type: "scan_library".into(),
                target_library_id: Some(lib.id.clone()),
                target_library_ids: vec![lib.id.clone()],
                target_node_ids: vec![],
                flow_id: None,
                action_config: json!({}),
                allow_overlap: false,
            })
            .await
            .unwrap();
        let running_auto = db
            .create_automation_run(
                &sync_auto.id,
                "manual",
                "running",
                "scanning",
                None,
                &[lib.id.clone()],
                &[],
                0,
                false,
            )
            .await
            .unwrap();
        let auto_wait = execute_ctl(CtlArgs {
            server: base.clone(),
            api_key: Some(created_key.api_key.clone()),
            json: true,
            action: CtlAction::Jobs {
                cmd: JobsCmd::Wait {
                    timeout: 1,
                    poll: 1,
                    ignore_errors: false,
                },
            },
        })
        .await;
        assert!(
            auto_wait.is_err(),
            "jobs wait must not report drained while an automation run is running"
        );
        // Now simulate: while waiting, the automation finishes, the old error file recovers (net file error delta == 0),
        // AND a new job fails — `jobs wait` MUST still detect the newly failed job!
        let db_bg = db.clone();
        let run_id_bg = running_auto.id.clone();
        let fid_bg = busy_file_id.clone();
        let lid_bg = lib.id.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let _ = db_bg
                .update_file_status(&fid_bg, helm_core::FileStatus::Completed, None)
                .await;
            let _ = db_bg
                .insert_job(&Job {
                    id: "job-new-fail".into(),
                    file_id: fid_bg.clone(),
                    library_id: lid_bg.clone(),
                    file_name: "busy.mkv".into(),
                    job_type: helm_core::JobType::Transcode,
                    engine: helm_core::MediaEngine::Ffmpeg,
                    node_id: "embedded".into(),
                    worker_slot: "cpu-0".into(),
                    status: helm_core::JobStatus::Failed,
                    priority: 0,
                    progress_pct: 50.0,
                    fps: 0.0,
                    speed: 0.0,
                    eta_secs: None,
                    current_step: "Failed".into(),
                    input_size_bytes: 4,
                    output_size_bytes: None,
                    command_preview: None,
                    started_at: "2026-12-14T20:05:00Z".into(),
                    finished_at: Some("2026-12-14T20:05:00Z".into()),
                    report_path: None,
                    error_summary: Some("brand new failure".into()),
                    quality_metrics: None,
                })
                .await;
            let _ = db_bg
                .finish_automation_run(&run_id_bg, "ok", "done")
                .await;
        });
        let net_zero_wait = execute_ctl(CtlArgs {
            server: base.clone(),
            api_key: Some(created_key.api_key.clone()),
            json: true,
            action: CtlAction::Jobs {
                cmd: JobsCmd::Wait {
                    timeout: 5,
                    poll: 1,
                    ignore_errors: false,
                },
            },
        })
        .await;
        assert!(
            net_zero_wait.is_err(),
            "jobs wait must detect newly failed job IDs even when net error file count did not increase"
        );

        server_task.abort();
    }
}
