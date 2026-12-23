pub(crate) mod library_basic;
mod local_media;
pub(crate) mod plugins;

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use clap::{Args, Subcommand};
use helm_core::{AutomationRunRecord, DashboardSummary, Job, RoutingWaitingReason};
use serde_json::{json, Value};
use url::Url;

pub use crate::ctl_admin::{BackupsCmd, ConfigHistoryCmd, FsCmd, LibrariesCmd};
pub use crate::ctl_config::{ConfigCmd, OutputFormat, ResolvedConnection};
pub use crate::ctl_mcp::{McpCmd, ServersCmd};
pub use crate::ctl_platform::{ApiCmd, CompletionShell, NotifyCmd, ServerCmd, SettingsCmd};

#[derive(Args, Debug, Clone)]
pub struct CtlArgs {
    /// Base URL of the Helm server (overrides saved profile; default: http://127.0.0.1:8484)
    #[arg(long, env = "HELM_SERVER_URL", global = true)]
    pub server: Option<String>,
    /// Optional API key (hlm_key_...) for authenticated Helm instances
    #[arg(long, env = "HELM_API_KEY", global = true, hide_env_values = true)]
    pub api_key: Option<String>,
    /// Optional session token (helm_session value) for cookie-based authentication
    #[arg(long, env = "HELM_SESSION_TOKEN", global = true, hide_env_values = true)]
    pub token: Option<String>,
    /// Select a named client profile from the config file
    #[arg(long, env = "HELM_PROFILE", global = true)]
    pub profile: Option<String>,
    /// Path to client configuration file (default: ~/.config/helm/config.json)
    #[arg(long, env = "HELM_CTL_CONFIG_FILE", global = true)]
    pub config_file: Option<PathBuf>,
    /// Per-request HTTP timeout in seconds (default 30). Place before the command.
    #[arg(long, env = "HELM_TIMEOUT")]
    pub timeout: Option<u64>,
    /// Trace redacted client configuration and HTTP requests/responses to stderr
    #[arg(short = 'v', long, global = true)]
    pub verbose: bool,
    /// Display format for results. Place before the command.
    #[arg(short = 'o', long, value_enum)]
    pub output: Option<OutputFormat>,
    /// Optional path to private CA PEM bundle for HTTPS server verification
    #[arg(long, env = "HELM_CA_CERT", global = true)]
    pub ca_cert: Option<std::path::PathBuf>,
    /// Output raw JSON suitable for scripts and jq
    #[arg(long, global = true)]
    pub json: bool,
    /// Auto-confirm destructive or mutating prompts
    #[arg(short = 'y', long, global = true)]
    pub yes: bool,
    /// Never prompt interactively on stdin (fail cleanly if confirmation is required)
    #[arg(long, global = true)]
    pub no_input: bool,
    #[command(subcommand)]
    pub action: CtlAction,
}

#[derive(Subcommand, Debug, Clone)]
pub enum QueueCmd {
    /// Show the default dispatch order and all available policies
    Show,
    /// Change the global dispatch order (administrator)
    Sort { order: String },
    /// Update queue preferences (administrator). Omitted settings stay unchanged.
    Priority {
        #[arg(long, value_parser = ["balanced", "transcode", "health_check"])]
        jobs: Option<String>,
        #[arg(long)]
        libraries: Option<bool>,
        #[arg(long)]
        files: Option<bool>,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum CtlAction {
    /// Inspect or change the default dispatch policy
    Queue { #[command(subcommand)] cmd: QueueCmd },
    /// Inspect and configure local and remote nodes
    #[command(alias="nodes")]
    Node { #[command(subcommand)] cmd: crate::ctl_workers::NodeCmd },
    /// Control worker slots and active jobs
    #[command(alias="workers")]
    Worker { #[command(subcommand)] cmd: crate::ctl_workers::WorkerCmd },
    /// Search, inspect and manage trusted plugins and repository revisions
    #[command(visible_alias = "plugins")]
    Plugin {
        #[command(subcommand)]
        cmd: plugins::PluginCmd,
    },
    /// Manage saved client server profiles and login sessions
    Config {
        #[command(subcommand)]
        cmd: ConfigCmd,
    },
    /// Inspect, configure, and test Discord & webhook notifications
    Notify {
        #[command(subcommand)]
        cmd: NotifyCmd,
    },
    /// Inspect server readiness, clock, database health, processes, and edition status
    Server {
        #[command(subcommand)]
        cmd: ServerCmd,
    },
    /// Read, describe, and update global server settings
    Settings {
        #[command(subcommand)]
        cmd: SettingsCmd,
    },
    /// Query a server database collection (read-only safe export)
    Db {
        /// Collection name (libraries, files, jobs, nodes, flows, automations, plugins, integrations, settings)
        collection: String,
        /// Optional record ID filter
        #[arg(long)]
        id: Option<String>,
        /// Maximum records to return (1..=500)
        #[arg(long, default_value_t = 100)]
        limit: usize,
        /// Pagination offset
        #[arg(long, default_value_t = 0)]
        offset: usize,
    },
    /// Retrieve media encoder/tool help output from the server
    ToolHelp {
        /// Tool name: ffmpeg, ffprobe, handbrake, mkvpropedit, mkvmerge
        tool: String,
        /// Optional FFmpeg/FFprobe help topic (e.g. encoder=libx265)
        #[arg(long)]
        topic: Option<String>,
    },
    /// Discover and call Helm REST API operations via OpenAPI
    Api {
        #[command(subcommand)]
        cmd: ApiCmd,
    },
    /// Assistant MCP tool discovery, calls, settings, config snippets, and local stdio bridge
    Mcp {
        #[command(subcommand)]
        cmd: McpCmd,
    },
    /// Manage and monitor multiple Helm servers (local + remote fleet summary)
    Servers {
        #[command(subcommand)]
        cmd: ServersCmd,
    },
    /// Generate shell completion script (bash, zsh, fish, powershell)
    Completions {
        #[arg(value_enum)]
        shell: CompletionShell,
    },
    /// Manage accounts, roles and sign-in methods
    User {
        #[command(subcommand)]
        cmd: crate::ctl_access::User,
    },
    /// Manage scoped credentials
    ApiKey {
        #[command(subcommand)]
        cmd: crate::ctl_access::Key,
    },
    /// Inspect and configure OpenID Connect
    Sso {
        #[command(subcommand)]
        cmd: crate::ctl_access::Sso,
    },
    /// Show server health, queue metrics, node status, and waiting reasons
    Status,
    /// Manage shared custom dashboards, hidden nodes and admin-only editing
    #[command(alias = "dashboards")]
    Dashboard {
        #[command(subcommand)]
        cmd: crate::ctl_dashboards::DashboardCmd,
    },
    /// Inspect committed storage history, inventory, resources and annual summaries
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
    /// List, requeue, adjust priority, or create sample clips for scanned files
    #[command(alias = "file")]
    Files {
        #[command(subcommand)]
        cmd: FilesCmd,
    },
    /// Compare staged outputs and review exact candidates
    Staged {
        #[command(subcommand)]
        cmd: crate::ctl_recovery::StagedCmd,
    },
    /// Inspect and remove unclaimed cache entries (admin)
    Cache {
        #[command(subcommand)]
        cmd: crate::ctl_recovery::CacheCmd,
    },
    /// Inspect, search, export, delete, cancel, or wait for jobs
    #[command(alias = "job")]
    Jobs {
        #[command(subcommand)]
        cmd: JobsCmd,
    },
    /// List or trigger automations
    #[command(visible_alias = "automation")]
    Automations {
        #[command(subcommand)]
        cmd: AutomationsCmd,
    },
    /// Manage hot SQLite database backups and progress status
    #[command(alias = "backup")]
    Backups {
        #[command(subcommand)]
        cmd: BackupsCmd,
    },
    /// Inspect and restore saved library and flow revisions
    ConfigHistory {
        #[command(subcommand)]
        cmd: ConfigHistoryCmd,
    },
    /// Browse server filesystem directories
    Fs {
        #[command(subcommand)]
        cmd: FsCmd,
    },
    /// Check, stage and activate native releases
    Updater {
        #[command(subcommand)]
        cmd: crate::ctl_system::UpdaterCmd,
    },
    /// Run a strictly allowlisted FFmpeg or HandBrakeCLI help query on the server
    HelpConsole {
        /// Tool to query (ffmpeg or handbrake)
        #[arg(value_parser = ["ffmpeg", "handbrake"])]
        tool: String,
        /// Allowlisted help topic (e.g. version, help, encoders, decoders, hwaccels, formats, filters, encoder_detail, decoder_detail, presets)
        #[arg(default_value = "version")]
        topic: String,
        /// Optional codec name for encoder_detail / decoder_detail
        #[arg(long)]
        target: Option<String>,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum StatsCmd {
    /// Compare finished job attempts with the preceding window.
    Query {
        #[arg(long,default_value="24h",value_parser=["1h","24h","3d","7d","30d","90d","180d","365d"])]
        range: String,
        #[arg(long,default_value="node",value_parser=["node","library","jobType","source","script","outcome","workerSlot","day","hour","week","month"])]
        group_by: String,
        #[arg(long)]
        library: Option<String>,
        #[arg(long)]
        node: Option<String>,
        #[arg(long,value_parser=["transcode","health_check"])]
        job_type: Option<String>,
        /// Choose standard queue jobs (default), automation jobs or both.
        #[arg(long,value_parser=["standard","automation","all"])]
        source: Option<String>,
        /// Filter by script-plugin launches recorded for a job.
        #[arg(long,value_parser=["recorded","unrecorded"])]
        script: Option<String>,
        #[arg(long,default_value_t=20,value_parser=clap::value_parser!(u16).range(1..=200))]
        limit: u16,
    },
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
    /// Show codec, resolution, container, stream, queue ETA and node-by-library inventory stats
    #[command(visible_aliases = ["pies", "streams"])]
    Inventory {
        /// Optional library ID filter
        #[arg(long)]
        library: Option<String>,
        /// Target video codec for conversion progress (e.g. hevc, av1, h264)
        #[arg(long, default_value = "hevc")]
        target_codec: String,
    },
    /// Show server CPU, memory, endpoint latency, active worker and verdict history
    #[command(visible_aliases = ["workers", "verdicts"])]
    Resources {
        #[arg(long, default_value = "24h", value_parser = ["1h", "24h", "3d", "7d", "30d", "180d"])]
        range: String,
    },
    /// Show calendar-year processing summary, storage impact and top nodes/libraries
    Annual {
        /// Four-digit calendar year (defaults to current UTC year)
        #[arg(long)]
        year: Option<i32>,
    },
    /// Exclude statistics for jobs whose reports were previously hidden (admin)
    ResetHidden,
    /// Exclude job statistics within a bounded RFC3339 date range (admin)
    ResetRange {
        /// Inclusive start timestamp (RFC3339, e.g. 2026-01-01T00:00:00Z)
        #[arg(long)]
        from: String,
        /// Exclusive end timestamp (RFC3339)
        #[arg(long)]
        to: String,
        /// Optional library ID filter
        #[arg(long)]
        library: Option<String>,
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
    #[command(flatten)]
    Recovery(crate::ctl_recovery::FileCmd),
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
    /// Generate a short FFmpeg sample clip from a scanned file while leaving the original intact
    Sample {
        id: String,
        /// Sample duration in seconds (default: 30, range 0.5..=300)
        #[arg(long, default_value_t = 30.0)]
        duration: f64,
        /// Start offset in seconds (default: 0, range 0..=86400)
        #[arg(long, default_value_t = 0.0)]
        start: f64,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum JobsCmd {
    /// List recent or active jobs (supports filtering and pagination past 200 rows)
    List {
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        library: Option<String>,
        #[arg(long)]
        job_type: Option<String>,
        #[arg(long)]
        node: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: u32,
        #[arg(long, default_value_t = 0)]
        offset: u32,
    },
    /// Inspect a single job report and optionally print full or tailed log lines
    Get {
        id: String,
        /// Include persisted execution log text
        #[arg(long)]
        log: bool,
        /// Limit log output to the last N lines
        #[arg(long)]
        lines: Option<usize>,
        /// Download the formatted report with filenames anonymized
        #[arg(long)]
        anonymize: bool,
    },
    /// Delete a single job report or bulk-delete filtered reports
    Delete {
        /// One or more job IDs to delete
        ids: Vec<String>,
        /// Delete all non-running jobs matching this status (e.g. failed, cancelled, completed)
        #[arg(long)]
        status: Option<String>,
        /// Delete non-running jobs in this library
        #[arg(long)]
        library: Option<String>,
        /// Delete non-running jobs of this type (transcode, health_check)
        #[arg(long)]
        job_type: Option<String>,
        /// Delete all non-running reports
        #[arg(long)]
        all: bool,
        /// Also remove statistical contribution from performance and annual summaries
        #[arg(long)]
        remove_stats: bool,
    },
    /// Show disk storage used by retained job report log files
    Storage,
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

pub use crate::ctl_automation::AutomationsCmd;

pub struct HelmCtlClient {
    base: Url,
    api_key: Option<String>,
    session_token: Option<String>,
    explicit_timeout: bool,
    verbose: bool,
    http: reqwest::Client,
}

impl HelmCtlClient {
    #[allow(dead_code)]
    pub fn new(server: &str, api_key: Option<String>) -> Result<Self> {
        Self::new_with_options(server, api_key, None, 30, false, false, None)
    }

    pub fn from_connection(conn: &ResolvedConnection) -> Result<Self> {
        let client = Self::new_with_options(
            &conn.server,
            conn.api_key.clone(),
            conn.session_token.clone(),
            conn.timeout_secs,
            conn.timeout_secs != 30,
            conn.verbose,
            conn.ca_cert.as_deref(),
        )?;
        if conn.verbose {
            eprintln!(
                "[helm:ctl] profile={} server={} apiKey={} sessionToken={} timeout={}s output={}",
                conn.profile_name,
                conn.server,
                crate::ctl_config::redact_secret(conn.api_key.as_deref())
                    .unwrap_or_else(|| "none".into()),
                crate::ctl_config::redact_secret(conn.session_token.as_deref())
                    .unwrap_or_else(|| "none".into()),
                conn.timeout_secs,
                conn.output.as_str(),
            );
        }
        Ok(client)
    }

    pub fn new_with_options(
        server: &str,
        api_key: Option<String>,
        session_token: Option<String>,
        timeout_secs: u64,
        explicit_timeout: bool,
        verbose: bool,
        ca_cert: Option<&std::path::Path>,
    ) -> Result<Self> {
        let base = crate::ctl_config::parse_server_url(server)?;
        let secs = timeout_secs.max(1);
        let http = helm_worker::tls::build_http_client(ca_cert, Some(Duration::from_secs(secs)), None, true)?;
        Ok(Self {
            base,
            api_key: api_key.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            session_token: session_token
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            explicit_timeout,
            verbose,
            http,
        })
    }

    pub(crate) fn base_url(&self) -> &Url {
        &self.base
    }

    pub(crate) fn http_client(&self) -> &reqwest::Client {
        &self.http
    }

    fn apply_auth_headers(
        &self,
        mut req: reqwest::RequestBuilder,
        method: &reqwest::Method,
        prefer_token: bool,
    ) -> reqwest::RequestBuilder {
        let use_session = if prefer_token {
            self.session_token.is_some()
        } else {
            self.api_key.is_none() && self.session_token.is_some()
        };
        if use_session {
            if let Some(tok) = &self.session_token {
                req = req.header("Cookie", format!("helm_session={tok}"));
                if !matches!(*method, reqwest::Method::GET | reqwest::Method::HEAD) {
                    let origin = self.base.origin().ascii_serialization();
                    req = req.header("Origin", origin);
                }
            }
        } else if let Some(key) = &self.api_key {
            req = req.header("X-API-Key", key);
        }
        req
    }

    pub(crate) async fn login_session(&self, username: &str, password: &str) -> Result<String> {
        let url = self.endpoint(&["api", "v1", "auth", "login"], &[])?;
        let origin = format!(
            "{}://{}{}",
            self.base.scheme(),
            self.base.host_str().unwrap_or("127.0.0.1"),
            self.base
                .port()
                .map(|p| format!(":{p}"))
                .unwrap_or_default()
        );
        let started = Instant::now();
        let resp = self
            .http
            .post(url.clone())
            .header("Origin", origin)
            .json(&json!({ "username": username, "password": password }))
            .send()
            .await
            .with_context(|| format!("Login request to {} failed", url))?;
        let status = resp.status();
        if self.verbose {
            eprintln!(
                "[helm:ctl] POST {} -> {} ({}ms)",
                url.path(),
                status.as_u16(),
                started.elapsed().as_millis()
            );
        }
        let cookie_val = resp
            .headers()
            .get_all(reqwest::header::SET_COOKIE)
            .iter()
            .filter_map(|h| h.to_str().ok())
            .find_map(|raw| {
                let first = raw.split(';').next()?.trim();
                first.strip_prefix("helm_session=").map(str::to_string)
            });
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            let detail = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v["error"].as_str().map(str::to_string))
                .unwrap_or(text);
            return Err(anyhow!("Login failed (HTTP {}): {}", status.as_u16(), detail));
        }
        cookie_val.ok_or_else(|| anyhow!("Server did not return a helm_session cookie"))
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

    pub(crate) fn transfer(
        &self,
        method: reqwest::Method,
        path: &[&str],
        query: &[(&str, String)],
    ) -> Result<reqwest::RequestBuilder> {
        let mut req = self
            .http
            .request(method, self.endpoint(path, query)?)
            .timeout(Duration::from_secs(86400));
        if let Some(key) = &self.api_key {
            req = req.header("X-API-Key", key);
        }
        Ok(req)
    }

    pub(crate) async fn request_json_status(
        &self,
        method: reqwest::Method,
        segments: &[&str],
        query: &[(&str, String)],
        body: Option<Value>,
    ) -> Result<(reqwest::StatusCode, Value)> {
        self.request_json_status_with_timeout(method, segments, query, body, None)
            .await
    }

    pub(crate) async fn request_json_status_with_timeout(
        &self,
        method: reqwest::Method,
        segments: &[&str],
        query: &[(&str, String)],
        body: Option<Value>,
        timeout: Option<Duration>,
    ) -> Result<(reqwest::StatusCode, Value)> {
        let url = self.endpoint(segments, query)?;
        let mut req = self.http.request(method.clone(), url.clone());
        if let Some(timeout) = timeout {
            req = req.timeout(timeout);
        } else if !self.explicit_timeout && matches!(segments, ["api", "v1", "files", "bulk"] | ["api", "v1", "files", _, "move" | "quarantine"] | ["api", "v1", "files", _, "quarantine", "restore"]) {
            req = req.timeout(Duration::from_secs(3600));
        } else if segments == ["api", "v1", "jobs", "search-logs"] && !self.explicit_timeout {
            // The server can finish a large individual report before paging.
            req = req.timeout(Duration::from_secs(300));
        }
        req = self.apply_auth_headers(req, &method, false);
        if let Some(b) = body {
            req = req.json(&b);
        }
        let started = Instant::now();
        let resp = req
            .send()
            .await
            .with_context(|| format!("Request to {} failed", url))?;
        let status = resp.status();
        if self.verbose {
            eprintln!(
                "[helm:ctl] {} {} -> {} ({}ms)",
                method,
                url.path(),
                status.as_u16(),
                started.elapsed().as_millis()
            );
        }
        let text = resp.text().await?;
        let parsed = if text.trim().is_empty() {
            json!({ "ok": status.is_success() })
        } else if status.is_success() {
            serde_json::from_str(&text)
                .with_context(|| format!("Invalid JSON response from {}", url.path()))?
        } else {
            serde_json::from_str(&text)
                .unwrap_or_else(|_| json!({ "error": text.trim().to_string() }))
        };
        Ok((status, parsed))
    }

    pub(crate) async fn request_raw_path(
        &self,
        method: reqwest::Method,
        path_and_query: &str,
        body: Option<Value>,
        prefer_token: bool,
    ) -> Result<Value> {
        let joined = format!(
            "{}{}",
            self.base.as_str().trim_end_matches('/'),
            if path_and_query.starts_with('/') {
                path_and_query.to_string()
            } else {
                format!("/{path_and_query}")
            }
        );
        let url = Url::parse(&joined)
            .with_context(|| format!("Invalid API call path '{path_and_query}'"))?;
        let mut req = self.http.request(method.clone(), url.clone());
        req = self.apply_auth_headers(req, &method, prefer_token);
        if let Some(b) = body {
            req = req.json(&b);
        }
        let started = Instant::now();
        let resp = req
            .send()
            .await
            .with_context(|| format!("Request to {} failed", url))?;
        let status = resp.status();
        if self.verbose {
            eprintln!(
                "[helm:ctl] {} {} -> {} ({}ms)",
                method,
                url.path(),
                status.as_u16(),
                started.elapsed().as_millis()
            );
        }
        let text = resp.text().await.unwrap_or_default();
        let parsed = if text.trim().is_empty() {
            json!({ "ok": status.is_success() })
        } else {
            serde_json::from_str(&text)
                .unwrap_or_else(|_| json!({ "raw": text.trim().to_string() }))
        };
        if !status.is_success() {
            let detail = parsed
                .get("error")
                .and_then(|e| e.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| parsed.to_string());
            return Err(anyhow!("HTTP {} from {}: {}", status.as_u16(), url.path(), detail));
        }
        Ok(parsed)
    }

    pub(crate) async fn request_json(
        &self,
        method: reqwest::Method,
        segments: &[&str],
        query: &[(&str, String)],
        body: Option<Value>,
    ) -> Result<Value> {
        let url = self.endpoint(segments, query)?;
        let (status, parsed) = self
            .request_json_status(method, segments, query, body)
            .await?;
        if !status.is_success() {
            let detail = parsed
                .get("error")
                .and_then(|e| e.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| parsed.to_string());
            return Err(anyhow!("HTTP {} from {}: {}", status.as_u16(), url.path(), detail));
        }
        Ok(parsed)
    }
}

pub async fn run_ctl(args: CtlArgs) -> Result<()> {
    let conn = crate::ctl_config::resolve_connection(&args).ok();
    let fmt = if args.json {
        OutputFormat::Json
    } else if let Some(o) = args.output {
        o
    } else if let Some(c) = conn {
        c.output
    } else {
        OutputFormat::Human
    };
    let out = execute_ctl(args).await?;
    if !(out.json.is_null() && out.human.is_empty()) {
        println!("{}", crate::ctl_config::format_output(&out, fmt)?);
    }
    Ok(())
}

pub struct CtlOutput {
    pub json: Value,
    pub human: String,
}

pub async fn execute_ctl(args: CtlArgs) -> Result<CtlOutput> {
    // Commands that do not require an active server connection up front
    match &args.action {
        CtlAction::Config { cmd } => {
            return crate::ctl_config::run_config_cmd(&args, cmd.clone()).await;
        }
        CtlAction::Completions { shell } => {
            return crate::with_cli_stack(|| crate::ctl_platform::generate_completions(*shell));
        }
        _ => {}
    }

    let conn = crate::ctl_config::resolve_connection(&args)?;
    let client = HelmCtlClient::from_connection(&conn)?;

    match args.action {
        CtlAction::Stats {
            cmd:
                StatsCmd::Query {
                    range,
                    group_by,
                    library,
                    node,
                    job_type,
                    source,
                    script,
                    limit,
                },
        } => {
            let mut query = vec![
                ("range", range),
                ("groupBy", group_by),
                ("limit", limit.to_string()),
            ];
            for (key, value) in [
                ("libraryId", library),
                ("nodeId", node),
                ("jobType", job_type),
                ("source", source),
                ("script", script),
            ] {
                if let Some(v) = value {
                    query.push((key, v));
                }
            }
            let data = client
                .request_json(
                    reqwest::Method::GET,
                    &["api", "v1", "stats", "query"],
                    &query,
                    None,
                )
                .await?;
            let mut human = format!(
                "{} attempts, {} failed, {} in previous window\n",
                data["current"]["jobs"], data["current"]["failed"], data["previous"]["jobs"]
            );
            for group in data["groups"].as_array().into_iter().flatten() {
                let m = &group["metrics"];
                human.push_str(&format!(
                    "{}  {} attempts  {} failed  p95 {}s\n",
                    group["name"].as_str().unwrap_or("?"),
                    m["jobs"],
                    m["failed"],
                    m["p95Secs"]
                ));
            }
            if data["truncated"] == true {
                human.push_str("Additional groups omitted. Increase --limit.");
            }
            Ok(CtlOutput { json: data, human })
        }
        CtlAction::Dashboard { cmd } => crate::ctl_dashboards::execute_dashboard(&client, cmd).await,
        CtlAction::HelpConsole {
            tool,
            topic,
            target,
        } => {
            let mut body = json!({ "tool": tool, "topic": topic });
            if let Some(t) = target {
                body["target"] = json!(t);
            }
            let data = client
                .request_json(
                    reqwest::Method::POST,
                    &["api", "v1", "system", "help-command"],
                    &[],
                    Some(body),
                )
                .await?;
            let human = data["output"].as_str().unwrap_or("").to_string();
            Ok(CtlOutput { json: data, human })
        }
        CtlAction::Node { cmd } => crate::ctl_workers::node(&client, cmd).await,
        CtlAction::Worker { cmd } => crate::ctl_workers::worker(&client, cmd).await,
        CtlAction::Cache { cmd } => crate::ctl_recovery::execute_cache(&client, cmd).await,
        CtlAction::Staged { cmd } => crate::ctl_recovery::execute_staged(&client, cmd).await,
        CtlAction::Plugin { cmd } => plugins::plugin(&client, cmd).await,
        CtlAction::Config { .. } | CtlAction::Completions { .. } => unreachable!(),
        CtlAction::Notify { cmd } => crate::ctl_platform::run_notify(&client, cmd).await,
        CtlAction::Server { cmd } => crate::ctl_platform::run_server(&client, cmd).await,
        CtlAction::Queue { cmd: QueueCmd::Show } => {
            let schema = crate::ctl_platform::run_settings(&client, SettingsCmd::Describe {
                group: Some("queue".into()),
            }).await?;
            let entry = schema.json["settings"].as_array()
                .and_then(|rows| rows.iter().find(|r| r["key"] == "queue_order"))
                .context("Server did not describe its queue policy")?;
            let order = entry["currentValue"].as_str().context("Missing queue order")?;
            let options = entry["allowedValues"].as_array().context("Missing dispatch policies")?
                .iter().filter_map(Value::as_str).collect::<Vec<_>>();
            let current = |key: &str| schema.json["settings"].as_array()
                .and_then(|rows| rows.iter().find(|r| r["key"] == key))
                .map(|row| &row["currentValue"]);
            let jobs = current("queue_priority").and_then(Value::as_str).unwrap_or("balanced");
            let libraries = current("alternate_libraries").and_then(Value::as_bool).unwrap_or(false);
            let files = current("use_file_priority").and_then(Value::as_bool).unwrap_or(true);
            Ok(CtlOutput {
                json: json!({"order": order, "available": options, "queuePriority": jobs,
                    "alternateLibraries": libraries, "useFilePriority": files}),
                human: format!("Default order: {order}\nQueue preference: {jobs}\nAlternate libraries: {libraries}\nUse file priority: {files}\nAvailable: {}", options.join(", ")),
            })
        }
        CtlAction::Queue { cmd: QueueCmd::Priority { jobs, libraries, files } } => {
            let mut patch = serde_json::Map::new();
            if let Some(value) = jobs { patch.insert("queue_priority".into(), json!(value)); }
            if let Some(value) = libraries { patch.insert("alternate_libraries".into(), json!(value)); }
            if let Some(value) = files { patch.insert("use_file_priority".into(), json!(value)); }
            if patch.is_empty() { anyhow::bail!("Specify --jobs, --libraries or --files"); }
            let updated = client.request_json(reqwest::Method::PUT, &["api", "v1", "system", "settings"],
                &[], Some(Value::Object(patch.clone()))).await?;
            for (key, value) in &patch {
                if updated.get(key) != Some(value) { anyhow::bail!("Server did not confirm {key}"); }
            }
            Ok(CtlOutput { human: format!("Updated queue preferences: {}", json!(patch)), json: Value::Object(patch) })
        }
        CtlAction::Queue { cmd: QueueCmd::Sort { order } } => {
            let parsed = helm_core::QueueOrder::from_str_strict(&order).map_err(|e| anyhow!(e))?;
            crate::ctl_platform::run_settings(&client, SettingsCmd::Set {
                key: "queue_order".into(), value: parsed.as_str().into(), force: false,
            }).await
        }
        CtlAction::Settings { cmd } => crate::ctl_platform::run_settings(&client, cmd).await,
        CtlAction::Db {
            collection,
            id,
            limit,
            offset,
        } => crate::ctl_platform::run_db(&client, collection, id, limit, offset).await,
        CtlAction::ToolHelp { tool, topic } => {
            crate::ctl_platform::run_tool_help(&client, tool, topic).await
        }
        CtlAction::Api { cmd } => crate::ctl_platform::run_api(&client, cmd).await,
        CtlAction::Mcp { cmd } => crate::ctl_mcp::dispatch_mcp(&client, cmd).await,
        CtlAction::Servers { cmd } => crate::ctl_mcp::dispatch_servers(&client, cmd).await,
        CtlAction::User { cmd } => crate::ctl_access::user(&client, cmd).await,
        CtlAction::ApiKey { cmd } => crate::ctl_access::key(&client, cmd).await,
        CtlAction::Sso { cmd } => crate::ctl_access::sso(&client, cmd).await,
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
        CtlAction::Stats {
            cmd: StatsCmd::Inventory { library, target_codec },
        } => {
            let mut query = vec![("targetCodec", target_codec)];
            if let Some(lib) = library {
                query.push(("libraryId", lib));
            }
            let data = client
                .request_json(
                    reqwest::Method::GET,
                    &["api", "v1", "stats", "inventory"],
                    &query,
                    None,
                )
                .await?;
            let human = format!(
                "{} files ({} probed, {} streams) · Target {} conversion: {}% ({}/{}) · Lifetime {} jobs",
                data["files"],
                data["probed"],
                data["streams"],
                data["targetCodec"]["codec"].as_str().unwrap_or("hevc"),
                data["targetCodec"]["pct"],
                data["targetCodec"]["matched"],
                data["targetCodec"]["totalVideo"],
                data["lifetime"]["totalJobs"],
            );
            Ok(CtlOutput { json: data, human })
        }
        CtlAction::Stats {
            cmd: StatsCmd::Resources { range },
        } => {
            let data = client
                .request_json(
                    reqwest::Method::GET,
                    &["api", "v1", "stats", "resources"],
                    &[("range", range)],
                    None,
                )
                .await?;
            let human = format!(
                "Window {}m (bucket {}m) · {} resource samples · {} tracked endpoints · CPU {:.1}%",
                data["windowMinutes"],
                data["bucketMinutes"],
                data["history"].as_array().map(|a| a.len()).unwrap_or(0),
                data["endpoints"].as_array().map(|a| a.len()).unwrap_or(0),
                data["current"]["cpuUsagePct"].as_f64().unwrap_or(0.0),
            );
            Ok(CtlOutput { json: data, human })
        }
        CtlAction::Stats {
            cmd: StatsCmd::Annual { year },
        } => {
            let mut query = Vec::new();
            if let Some(y) = year {
                query.push(("year", y.to_string()));
            }
            let data = client
                .request_json(
                    reqwest::Method::GET,
                    &["api", "v1", "stats", "annual"],
                    &query,
                    None,
                )
                .await?;
            let human = format!(
                "Year {}: {} jobs ({} succeeded, {} failed, {} cancelled) · {} active days · net {} B",
                data["year"],
                data["jobs"],
                data["succeeded"],
                data["failed"],
                data["cancelled"],
                data["activeDays"],
                data["netBytes"],
            );
            Ok(CtlOutput { json: data, human })
        }
        CtlAction::Stats {
            cmd: StatsCmd::ResetHidden,
        } => {
            let data = client
                .request_json(
                    reqwest::Method::POST,
                    &["api", "v1", "stats", "reset-hidden"],
                    &[],
                    Some(json!({})),
                )
                .await?;
            let human = format!("Excluded {} hidden job(s) from statistics", data["affected"]);
            Ok(CtlOutput { json: data, human })
        }
        CtlAction::Stats {
            cmd: StatsCmd::ResetRange { from, to, library },
        } => {
            let data = client
                .request_json(
                    reqwest::Method::POST,
                    &["api", "v1", "stats", "reset-range"],
                    &[],
                    Some(json!({ "from": from, "to": to, "libraryId": library })),
                )
                .await?;
            let human = format!(
                "Excluded {} job(s) in range [{} .. {}) from statistics",
                data["affected"],
                data["from"].as_str().unwrap_or(""),
                data["to"].as_str().unwrap_or(""),
            );
            Ok(CtlOutput { json: data, human })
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
                format!("Helm Server {} ({})", version, conn.server),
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
        CtlAction::Libraries { cmd } => crate::ctl_admin::execute_libraries(&client, cmd).await,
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
            FilesCmd::Recovery(cmd) => crate::ctl_recovery::execute_file(&client, cmd).await,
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
            FilesCmd::Sample {
                id,
                duration,
                start,
            } => {
                if !(0.5..=300.0).contains(&duration) {
                    return Err(anyhow!("--duration must be between 0.5 and 300 seconds"));
                }
                if !(0.0..=86_400.0).contains(&start) {
                    return Err(anyhow!("--start must be between 0 and 86400 seconds"));
                }
                let res = client
                    .request_json(
                        reqwest::Method::POST,
                        &["api", "v1", "files", &id, "sample"],
                        &[],
                        Some(json!({
                            "durationSecs": duration,
                            "startSecs": start,
                        })),
                    )
                    .await?;
                let actual = res["actualDurationSecs"]
                    .as_f64()
                    .map(|d| format!("{d:.2}s"))
                    .unwrap_or_else(|| "unknown".into());
                Ok(CtlOutput {
                    json: res.clone(),
                    human: format!(
                        "Created sample clip {} ({actual}, {} B, sourceIntact={})",
                        res["samplePath"].as_str().unwrap_or("?"),
                        res["sizeBytes"].as_u64().unwrap_or(0),
                        res["sourceIntact"].as_bool().unwrap_or(false),
                    ),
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
            JobsCmd::List {
                status,
                library,
                job_type,
                node,
                limit,
                offset,
            } => {
                let mut query = vec![
                    ("limit", limit.clamp(1, 500).to_string()),
                    ("offset", offset.to_string()),
                ];
                for (k, v) in [
                    ("status", status),
                    ("libraryId", library),
                    ("jobType", job_type),
                    ("nodeId", node),
                ] {
                    if let Some(val) = v {
                        query.push((k, val));
                    }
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
                            let node_id = j.get("nodeId").and_then(|v| v.as_str()).unwrap_or("");
                            let slot = j.get("workerSlot").and_then(|v| v.as_str()).unwrap_or("");
                            let fname = j.get("fileName").and_then(|v| v.as_str()).unwrap_or("");
                            lines.push(format!(
                                "{id}  [{st}]  {job_type}  {node_id}/{slot}  {fname}"
                            ));
                        }
                    }
                }
                Ok(CtlOutput {
                    json: res,
                    human: lines.join("\n"),
                })
            }
            JobsCmd::Get {
                id,
                log,
                lines: tail_lines,
                anonymize,
            } => {
                if anonymize {
                    let resp = client
                        .transfer(
                            reqwest::Method::GET,
                            &["api", "v1", "jobs", &id, "download"],
                            &[("anonymize", "true".into())],
                        )?
                        .send()
                        .await?
                        .error_for_status()?;
                    let text = resp.text().await?;
                    let body = if let Some(n) = tail_lines {
                        let all: Vec<&str> = text.lines().collect();
                        let start = all.len().saturating_sub(n);
                        all[start..].join("\n")
                    } else {
                        text
                    };
                    return Ok(CtlOutput {
                        json: json!({ "jobId": id, "anonymized": true, "report": body }),
                        human: body,
                    });
                }
                let job = client
                    .request_json(reqwest::Method::GET, &["api", "v1", "jobs", &id], &[], None)
                    .await?;
                let mut log_text = None;
                if log || tail_lines.is_some() {
                    let lr = client
                        .request_json(
                            reqwest::Method::GET,
                            &["api", "v1", "jobs", &id, "log"],
                            &[],
                            None,
                        )
                        .await?;
                    let raw = lr["log"].as_str().unwrap_or("").to_string();
                    log_text = Some(if let Some(n) = tail_lines {
                        let all: Vec<&str> = raw.lines().collect();
                        let start = all.len().saturating_sub(n);
                        all[start..].join("\n")
                    } else {
                        raw
                    });
                }
                let mut human = format!(
                    "Job {} · {} · {} ({}) · node {} [{}]\nStarted: {} · Finished: {}",
                    job["id"].as_str().unwrap_or(&id),
                    job["fileName"].as_str().unwrap_or("?"),
                    job["status"].as_str().unwrap_or("?"),
                    job["jobType"].as_str().unwrap_or("?"),
                    job["nodeId"].as_str().unwrap_or("?"),
                    job["workerSlot"].as_str().unwrap_or("?"),
                    job["startedAt"].as_str().unwrap_or("?"),
                    job["finishedAt"].as_str().unwrap_or("—"),
                );
                if let Some(text) = &log_text {
                    human.push_str("\n---\n");
                    human.push_str(text);
                }
                let mut payload = job;
                if let Some(text) = log_text {
                    if let Some(obj) = payload.as_object_mut() {
                        obj.insert("log".into(), json!(text));
                    }
                }
                Ok(CtlOutput {
                    json: payload,
                    human,
                })
            }
            JobsCmd::Delete {
                ids,
                status,
                library,
                job_type,
                all,
                remove_stats,
            } => {
                if ids.len() == 1 && status.is_none() && library.is_none() && job_type.is_none() && !all {
                    let id = &ids[0];
                    let res = client
                        .request_json(
                            reqwest::Method::DELETE,
                            &["api", "v1", "jobs", id],
                            &[("removeStats", remove_stats.to_string())],
                            None,
                        )
                        .await?;
                    return Ok(CtlOutput {
                        human: format!(
                            "Deleted report {} (freed {} B, removeStats={})",
                            id, res["freedBytes"], remove_stats
                        ),
                        json: res,
                    });
                }
                let res = client
                    .request_json(
                        reqwest::Method::POST,
                        &["api", "v1", "jobs", "delete"],
                        &[],
                        Some(json!({
                            "jobIds": if ids.is_empty() { None } else { Some(ids) },
                            "status": status,
                            "libraryId": library,
                            "jobType": job_type,
                            "all": all,
                            "removeStats": remove_stats,
                        })),
                    )
                    .await?;
                Ok(CtlOutput {
                    human: format!(
                        "Deleted {} report(s), skipped {} running (freed {} B)",
                        res["deleted"], res["skippedRunning"], res["freedBytes"]
                    ),
                    json: res,
                })
            }
            JobsCmd::Storage => {
                let res = client
                    .request_json(
                        reqwest::Method::GET,
                        &["api", "v1", "jobs", "storage"],
                        &[],
                        None,
                    )
                    .await?;
                Ok(CtlOutput {
                    human: format!(
                        "{} report log file(s) · {} B on disk · {} hidden-report job(s) still counted in stats",
                        res["reportCount"], res["totalBytes"], res["hiddenStatsCount"]
                    ),
                    json: res,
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
        CtlAction::Automations { cmd } => crate::ctl_automation::execute(&client, cmd).await,
        CtlAction::Backups { cmd } => crate::ctl_admin::execute_backups(&client, cmd).await,
        CtlAction::ConfigHistory { cmd } => {
            crate::ctl_admin::execute_config_history(&client, cmd).await
        }
        CtlAction::Fs { cmd } => crate::ctl_admin::execute_fs(&client, cmd).await,
        CtlAction::Updater { cmd } => crate::ctl_system::execute_updater(&client, cmd).await,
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

    #[test]
    fn client_options_are_distinct_from_file_job_and_cache_arguments() {
        use clap::Parser;
        fn parse(line: &str) -> CtlArgs {
            let cli = crate::with_cli_stack(|| crate::Cli::try_parse_from(line.split_whitespace()))
                .unwrap()
                .unwrap();
            let crate::Commands::Ctl(args) = cli.command else { panic!("expected ctl") };
            args
        }

        for dimension in ["week", "month", "outcome", "workerSlot", "source", "script"] {
            let args = parse(&format!("helm ctl stats query --range 3d --group-by {dimension} --source all --script recorded"));
            assert!(matches!(args.action, CtlAction::Stats {
                cmd: StatsCmd::Query { range, group_by, source, script, .. }
            } if range == "3d" && group_by == dimension && source.as_deref() == Some("all")
                && script.as_deref() == Some("recorded")));
        }

        let files = parse("helm ctl --output yaml files refresh-tracks in.mkv --output out.mkv");
        assert_eq!(files.output, Some(OutputFormat::Yaml));
        assert!(matches!(files.action, CtlAction::Files {
            cmd: FilesCmd::RefreshTracks { output, .. }
        } if output == std::path::Path::new("out.mkv")));

        let jobs = parse("helm ctl --timeout 8 jobs wait --timeout 90");
        assert_eq!(jobs.timeout, Some(8));
        assert!(matches!(jobs.action, CtlAction::Jobs {
            cmd: JobsCmd::Wait { timeout: 90, .. }
        }));

        let cache = parse("helm ctl --token session cache delete entry");
        assert_eq!(cache.token.as_deref(), Some("session"));
        assert!(matches!(cache.action, CtlAction::Cache {
            cmd: crate::ctl_recovery::CacheCmd::Delete { token }
        } if token == "entry"));
    }

    fn mk_args(server: impl Into<String>, api_key: Option<String>, action: CtlAction) -> CtlArgs {
        CtlArgs {
            ca_cert: None,
            server: Some(server.into()),
            api_key,
            token: None,
            profile: None,
            config_file: None,
            timeout: None,
            verbose: false,
            output: None,
            json: true,
            yes: true,
            no_input: true,
            action,
        }
    }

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
            auth_runtime: helm_server::auth::AuthRuntime::default(),
            runtime: helm_server::runtime::RuntimeContext::for_tests(tmp.path()),
        };
        let app = build_router(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let server_task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        // Without API key -> 401 on protected endpoint
        let unauth = execute_ctl(mk_args(
            base.clone(),
            None,
            CtlAction::Libraries {
                cmd: LibrariesCmd::List { full: false },
            },
        ))
        .await;
        assert!(unauth.is_err(), "unauthenticated ctl call must fail when auth is enabled");

        let search = |api_key| {
            mk_args(
                base.clone(),
                api_key,
                CtlAction::Jobs {
                    cmd: JobsCmd::Search {
                        query: "encode error & detail".into(),
                        status: None,
                        library: None,
                        job_type: None,
                        limit: 1,
                        cursor: None,
                    },
                },
            )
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
        let status = execute_ctl(mk_args(
            base.clone(),
            Some(created_key.api_key.clone()),
            CtlAction::Status,
        ))
        .await
        .unwrap();
        assert_eq!(status.json["health"]["version"], "test-ctl");

        let wait_out = execute_ctl(mk_args(
            base.clone(),
            Some(created_key.api_key.clone()),
            CtlAction::Jobs {
                cmd: JobsCmd::Wait {
                    timeout: 5,
                    poll: 1,
                    ignore_errors: false,
                },
            },
        ))
        .await
        .unwrap();
        assert_eq!(wait_out.json["drained"], true);

        let b_create = execute_ctl(mk_args(
            base.clone(),
            Some(created_key.api_key.clone()),
            CtlAction::Backups {
                cmd: BackupsCmd::Create { background: false },
            },
        ))
        .await
        .unwrap();
        assert!(b_create.human.contains("Created hot database backup"));

        let b_list = execute_ctl(mk_args(
            base.clone(),
            Some(created_key.api_key.clone()),
            CtlAction::Backups {
                cmd: BackupsCmd::List { full: false },
            },
        ))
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
            ca_cert: None,
            server: Some(base.clone()),
            token: None,
            profile: None,
            config_file: None,
            timeout: None,
            verbose: false,
            output: None,
            yes: true,
            no_input: true,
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

        let busy_wait = execute_ctl(mk_args(
            base.clone(),
            Some(created_key.api_key.clone()),
            CtlAction::Jobs {
                cmd: JobsCmd::Wait {
                    timeout: 1,
                    poll: 1,
                    ignore_errors: false,
                },
            },
        ))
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

        let jobs_out = execute_ctl(mk_args(
            base.clone(),
            Some(created_key.api_key.clone()),
            CtlAction::Jobs {
                cmd: JobsCmd::List {
                    status: Some("failed".into()),
                    library: None,
                    job_type: None,
                    node: None,
                    limit: 10,
                    offset: 0,
                },
            },
        ))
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
        let auto_wait = execute_ctl(mk_args(
            base.clone(),
            Some(created_key.api_key.clone()),
            CtlAction::Jobs {
                cmd: JobsCmd::Wait {
                    timeout: 1,
                    poll: 1,
                    ignore_errors: false,
                },
            },
        ))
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
        let net_zero_wait = execute_ctl(mk_args(
            base.clone(),
            Some(created_key.api_key.clone()),
            CtlAction::Jobs {
                cmd: JobsCmd::Wait {
                    timeout: 5,
                    poll: 1,
                    ignore_errors: false,
                },
            },
        ))
        .await;
        assert!(
            net_zero_wait.is_err(),
            "jobs wait must detect newly failed job IDs even when net error file count did not increase"
        );

        server_task.abort();
    }

    #[tokio::test]
    async fn ctl_profiles_token_timeout_formatting_platform_and_completions() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::connect(&tmp.path().join("helm.db")).await.unwrap();
        let pw_hash = helm_server::auth::hash_password("CliProfilePass123!".into())
            .await
            .unwrap();
        let _admin = db
            .create_initial_admin_user("profadmin", &pw_hash)
            .await
            .unwrap()
            .expect("admin user");

        let (events_tx, _) = broadcast::channel(64);
        let workers = WorkerManager::new(
            db.clone(),
            events_tx.clone(),
            tmp.path().to_path_buf(),
            "0.1.0-cli".into(),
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
            runtime: helm_server::runtime::RuntimeContext::for_tests(tmp.path()),
            db: db.clone(),
            workers,
            watchers,
            events: events_tx,
            data_dir: tmp.path().to_path_buf(),
            web_dir: None,
            started_at: Instant::now(),
            version: "0.1.0-cli".into(),
            login_limiter: LoginRateLimiter::default(),
            backups: BackupCoordinator::default(),
            oidc_states: OidcStateStore::default(),
            auth_runtime: helm_server::auth::AuthRuntime::default(),
        };
        let app = build_router(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let server_task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let cfg_file = tmp.path().join("client-config.json");
        let prof_args = |profile: Option<&str>, action: CtlAction| CtlArgs {
            ca_cert: None,
            server: None,
            api_key: None,
            token: None,
            profile: profile.map(str::to_string),
            config_file: Some(cfg_file.clone()),
            timeout: None,
            verbose: false,
            output: None,
            json: false,
            yes: true,
            no_input: true,
            action,
        };

        // 1. config init, list, use, set, unset, show
        let init_out = execute_ctl(prof_args(
            None,
            CtlAction::Config {
                cmd: ConfigCmd::Init {
                    name: "prod".into(),
                    server_url: Some(base.clone()),
                    key: None,
                    activate: true,
                },
            },
        ))
        .await
        .unwrap();
        assert_eq!(init_out.json["profile"], "prod");

        execute_ctl(prof_args(
            None,
            CtlAction::Config {
                cmd: ConfigCmd::Use {
                    name: "staging".into(),
                    create: true,
                    server_url: Some("http://127.0.0.1:1".into()),
                },
            },
        ))
        .await
        .unwrap();
        let list_out = execute_ctl(prof_args(
            None,
            CtlAction::Config {
                cmd: ConfigCmd::List,
            },
        ))
        .await
        .unwrap();
        assert_eq!(list_out.json["profiles"].as_array().unwrap().len(), 2);

        execute_ctl(prof_args(
            Some("prod"),
            CtlAction::Config {
                cmd: ConfigCmd::Set {
                    key: "timeout".into(),
                    value: "15".into(),
                },
            },
        ))
        .await
        .unwrap();

        // 2. config login -> stores session token; subsequent calls work via --profile prod alone
        let login_out = execute_ctl(prof_args(
            Some("prod"),
            CtlAction::Config {
                cmd: ConfigCmd::Login {
                    username: "profadmin".into(),
                    password: Some("CliProfilePass123!".into()),
                    password_stdin: false,
                },
            },
        ))
        .await
        .unwrap();
        assert_eq!(login_out.json["loggedIn"], true);

        // Read raw stored token and verify --token works standalone without config file!
        let saved_cfg = crate::ctl_config::load_config_file(&cfg_file).unwrap();
        let raw_tok = saved_cfg.profiles["prod"]
            .session_token
            .clone()
            .expect("session_token saved");

        let show_out = execute_ctl(prof_args(
            Some("prod"),
            CtlAction::Config {
                cmd: ConfigCmd::Show,
            },
        ))
        .await
        .unwrap();
        assert_eq!(show_out.json["hasSessionToken"], true);
        assert!(!show_out.human.contains(&raw_tok), "config show must redact token");

        // Standalone --token auth on server time & db-status & settings & api & db
        let token_only = |action: CtlAction| CtlArgs {
            ca_cert: None,
            server: Some(base.clone()),
            api_key: None,
            token: Some(raw_tok.clone()),
            profile: None,
            config_file: None,
            timeout: None,
            verbose: true,
            output: None,
            json: false,
            yes: true,
            no_input: true,
            action,
        };

        let time_out = execute_ctl(token_only(CtlAction::Server {
            cmd: ServerCmd::Time,
        }))
        .await
        .unwrap();
        assert!(time_out.json["utc"].as_str().is_some());
        // Verify all output formatters (table, yaml, json, human)
        for fmt in [
            OutputFormat::Human,
            OutputFormat::Table,
            OutputFormat::Json,
            OutputFormat::Yaml,
        ] {
            let rendered = crate::ctl_config::format_output(&time_out, fmt).unwrap();
            assert!(!rendered.trim().is_empty());
        }

        let db_st = execute_ctl(token_only(CtlAction::Server {
            cmd: ServerCmd::DbStatus,
        }))
        .await
        .unwrap();
        assert_eq!(db_st.json["ok"], true);

        let ready_out = execute_ctl(token_only(CtlAction::Server {
            cmd: ServerCmd::Ready { nodes: 1 },
        }))
        .await
        .unwrap();
        assert_eq!(ready_out.json["ready"], true);

        let set_res = execute_ctl(token_only(CtlAction::Settings {
            cmd: SettingsCmd::Set {
                key: "queue_order".into(),
                value: "largest_first".into(),
                force: false,
            },
        }))
        .await
        .unwrap();
        assert_eq!(set_res.json["value"], "largest_first");

        let desc_res = execute_ctl(token_only(CtlAction::Settings {
            cmd: SettingsCmd::Describe {
                group: Some("queue".into()),
            },
        }))
        .await
        .unwrap();
        assert_eq!(desc_res.json["settings"][0]["key"], "queue_order");
        let queue = |cmd| token_only(CtlAction::Queue { cmd });
        execute_ctl(queue(QueueCmd::Sort { order: "duration_desc".into() })).await.unwrap();
        execute_ctl(queue(QueueCmd::Priority {
            jobs: Some("health_check".into()), libraries: Some(true), files: Some(false),
        })).await.unwrap();
        let policy = execute_ctl(queue(QueueCmd::Show)).await.unwrap();
        assert_eq!(policy.json["order"], "duration_desc");
        assert_eq!(policy.json["queuePriority"], "health_check");
        assert_eq!(policy.json["alternateLibraries"], true);
        assert_eq!(policy.json["useFilePriority"], false);
        assert_eq!(policy.json["available"], json!(helm_core::QueueOrder::ALL));
        assert!(execute_ctl(queue(QueueCmd::Sort { order: "random".into() })).await.is_err());

        let api_list = execute_ctl(token_only(CtlAction::Api {
            cmd: ApiCmd::List {
                tag: None,
                all: false,
                compact: true,
            },
        }))
        .await
        .unwrap();
        assert!(api_list.json["count"].as_u64().unwrap() > 10);

        let api_call = execute_ctl(token_only(CtlAction::Api {
            cmd: ApiCmd::Call {
                path: "/system/time".into(),
                method: Some("GET".into()),
                data: None,
                use_token: true,
            },
        }))
        .await
        .unwrap();
        assert!(api_call.json["unixMs"].as_i64().is_some());

        let db_out = execute_ctl(token_only(CtlAction::Db {
            collection: "libraries".into(),
            id: None,
            limit: 10,
            offset: 0,
        }))
        .await
        .unwrap();
        assert_eq!(db_out.json["readOnly"], true);

        // 3. --no-input without --yes must reject destructive config delete; --yes succeeds
        let no_yes = execute_ctl(CtlArgs {
            ca_cert: None,
            server: None,
            api_key: None,
            token: None,
            profile: None,
            config_file: Some(cfg_file.clone()),
            timeout: None,
            verbose: false,
            output: None,
            json: false,
            yes: false,
            no_input: true,
            action: CtlAction::Config {
                cmd: ConfigCmd::Delete {
                    name: "staging".into(),
                },
            },
        })
        .await;
        assert!(no_yes.is_err());

        let with_yes = execute_ctl(prof_args(
            None,
            CtlAction::Config {
                cmd: ConfigCmd::Delete {
                    name: "staging".into(),
                },
            },
        ))
        .await
        .unwrap();
        assert_eq!(with_yes.json["deleted"], true);

        // 4. --timeout 1 against slow handler fails promptly
        let slow_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let slow_addr = slow_listener.local_addr().unwrap();
        let slow_srv = tokio::spawn(async move {
            let Ok((_sock, _)) = slow_listener.accept().await else {
                return;
            };
            tokio::time::sleep(Duration::from_secs(5)).await;
        });
        let started = Instant::now();
        let timed_out = execute_ctl(CtlArgs {
            ca_cert: None,
            server: Some(format!("http://{slow_addr}")),
            api_key: None,
            token: None,
            profile: None,
            config_file: None,
            timeout: Some(1),
            verbose: false,
            output: None,
            json: false,
            yes: true,
            no_input: true,
            action: CtlAction::Server {
                cmd: ServerCmd::Time,
            },
        })
        .await;
        assert!(timed_out.is_err());
        assert!(started.elapsed() < Duration::from_secs(4));
        slow_srv.abort();

        // 5. completions for all 4 shells
        for shell in [
            CompletionShell::Bash,
            CompletionShell::Zsh,
            CompletionShell::Fish,
            CompletionShell::Powershell,
        ] {
            let comp = execute_ctl(prof_args(None, CtlAction::Completions { shell }))
                .await
                .unwrap();
            assert!(comp.human.contains("helm"));
        }

        // 6. config logout clears session token
        execute_ctl(prof_args(
            Some("prod"),
            CtlAction::Config {
                cmd: ConfigCmd::Logout,
            },
        ))
        .await
        .unwrap();
        let after_logout = crate::ctl_config::load_config_file(&cfg_file).unwrap();
        assert!(after_logout.profiles["prod"].session_token.is_none());

        server_task.abort();
    }
}
