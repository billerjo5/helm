use std::collections::BTreeMap;
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use clap::{Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::ctl::{CtlArgs, CtlOutput, HelmCtlClient};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutputFormat {
    Human,
    Table,
    Json,
    Yaml,
}

impl OutputFormat {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Table => "table",
            Self::Json => "json",
            Self::Yaml => "yaml",
        }
    }

    pub fn parse_str(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "human" | "text" => Ok(Self::Human),
            "table" => Ok(Self::Table),
            "json" => Ok(Self::Json),
            "yaml" | "yml" => Ok(Self::Yaml),
            other => Err(anyhow!(
                "Invalid output format '{other}' (expected human, table, json, or yaml)"
            )),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<OutputFormat>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientConfigFile {
    #[serde(default)]
    pub active_profile: Option<String>,
    #[serde(default)]
    pub profiles: BTreeMap<String, ProfileConfig>,
}

#[derive(Debug, Clone)]
pub struct ResolvedConnection {
    pub ca_cert: Option<PathBuf>,
    pub config_path: PathBuf,
    pub profile_name: String,
    pub server: String,
    pub api_key: Option<String>,
    pub session_token: Option<String>,
    pub timeout_secs: u64,
    pub output: OutputFormat,
    pub verbose: bool,
    pub yes: bool,
    pub no_input: bool,
}

#[derive(Subcommand, Debug, Clone)]
pub enum ConfigCmd {
    /// Initialize a new saved server profile
    Init {
        /// Profile name (default: default)
        #[arg(default_value = "default")]
        name: String,
        /// Server base URL
        #[arg(long)]
        server_url: Option<String>,
        /// Optional API key to save in the profile
        #[arg(long)]
        key: Option<String>,
        /// Set this profile as the active profile
        #[arg(long, default_value_t = true)]
        activate: bool,
    },
    /// Show the current resolved connection and active profile (secrets redacted)
    Show,
    /// List all saved profiles in the client configuration file
    List,
    /// Select the active profile (optionally creating it if missing)
    Use {
        name: String,
        /// Create the profile if it does not exist yet
        #[arg(long)]
        create: bool,
        /// Optional server URL when creating a new profile
        #[arg(long)]
        server_url: Option<String>,
    },
    /// Delete a saved profile
    Delete { name: String },
    /// Set a property on the selected/active profile (server, api-key, token, timeout, output, username)
    Set { key: String, value: String },
    /// Unset a property on the selected/active profile
    Unset { key: String },
    /// Authenticate with a local Helm account and store the session token in the active profile
    Login {
        #[arg(long)]
        username: String,
        /// Password (prefer --password-stdin or HELM_PASSWORD in scripts)
        #[arg(long, env = "HELM_PASSWORD", hide_env_values = true)]
        password: Option<String>,
        /// Read password from stdin
        #[arg(long)]
        password_stdin: bool,
    },
    /// Revoke and discard the stored session token for the active profile
    Logout,
}

pub fn default_config_path() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.trim().is_empty() {
            return PathBuf::from(xdg).join("helm").join("config.json");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home)
                .join(".config")
                .join("helm")
                .join("config.json");
        }
    }
    PathBuf::from(".helm-config.json")
}

pub fn load_config_file(path: &Path) -> Result<ClientConfigFile> {
    if !path.exists() {
        return Ok(ClientConfigFile::default());
    }
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("Failed reading config file '{}'", path.display()))?;
    if text.trim().is_empty() {
        return Ok(ClientConfigFile::default());
    }
    serde_json::from_str(&text)
        .with_context(|| format!("Invalid JSON in config file '{}'", path.display()))
}

pub fn save_config_file(path: &Path, cfg: &ClientConfigFile) -> Result<()> {
    use std::io::Write;

    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)
        .with_context(|| format!("Failed creating config directory '{}'", parent.display()))?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut file, cfg)?;
    file.flush()?;
    file.persist(path)
        .with_context(|| format!("Failed replacing config file '{}'", path.display()))?;
    Ok(())
}

pub fn redact_secret(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim();
    if s.is_empty() {
        return None;
    }
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= 6 {
        Some("••••••".to_string())
    } else {
        let tail: String = chars[chars.len() - 4..].iter().collect();
        Some(format!("••••{tail}"))
    }
}

const DEFAULT_SERVER: &str = "http://127.0.0.1:8484";

fn supplied_secret(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

pub(crate) fn parse_server_url(server: &str) -> Result<url::Url> {
    let url = url::Url::parse(server.trim().trim_end_matches('/'))
        .map_err(|_| anyhow!("Invalid Helm server URL"))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(anyhow!("Helm server URL must use http:// or https://"));
    }
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(anyhow!(
            "Helm server URL must omit credentials, query parameters and fragments"
        ));
    }
    Ok(url)
}

fn set_profile_server(profile: &mut ProfileConfig, server: Option<String>) -> Result<()> {
    let current = parse_server_url(profile.server.as_deref().unwrap_or(DEFAULT_SERVER));
    let next = parse_server_url(server.as_deref().unwrap_or(DEFAULT_SERVER))?;
    if current.is_err() || current.ok().as_ref() != Some(&next) {
        profile.api_key = None;
        profile.session_token = None;
        profile.username = None;
    }
    profile.server = server.map(|_| next.to_string());
    Ok(())
}

pub fn resolve_connection(args: &CtlArgs) -> Result<ResolvedConnection> {
    let config_path = args.config_file.clone().unwrap_or_else(default_config_path);
    let cfg = load_config_file(&config_path)?;

    let profile_name = args
        .profile
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| cfg.active_profile.clone())
        .unwrap_or_else(|| "default".to_string());

    if let Some(explicit) = args.profile.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !cfg.profiles.is_empty() && !cfg.profiles.contains_key(explicit) {
            return Err(anyhow!(
                "Profile '{}' not found in '{}'",
                explicit,
                config_path.display()
            ));
        }
    }

    let profile = cfg.profiles.get(&profile_name).cloned().unwrap_or_default();

    let profile_server = profile.server.as_deref().unwrap_or(DEFAULT_SERVER);
    let server = args.server.as_deref().unwrap_or(profile_server);
    let server = parse_server_url(server)?
        .as_str()
        .trim_end_matches('/')
        .to_string();
    let same_server = parse_server_url(profile_server)
        .is_ok_and(|stored| stored.as_str().trim_end_matches('/') == server);
    let explicit_key = supplied_secret(args.api_key.as_deref());
    let explicit_token = supplied_secret(args.token.as_deref());
    let use_saved_credentials = same_server && explicit_key.is_none() && explicit_token.is_none();
    let api_key =
        explicit_key.or_else(|| use_saved_credentials.then_some(profile.api_key).flatten());
    let session_token = explicit_token.or_else(|| {
        use_saved_credentials
            .then_some(profile.session_token)
            .flatten()
    });

    let timeout_secs = args.timeout.or(profile.timeout_secs).unwrap_or(30).max(1);

    let output = if args.json {
        OutputFormat::Json
    } else {
        args.output.or(profile.output).unwrap_or(OutputFormat::Human)
    };

    Ok(ResolvedConnection {
        ca_cert: args.ca_cert.clone(),
        config_path,
        profile_name,
        server,
        api_key,
        session_token,
        timeout_secs,
        output,
        verbose: args.verbose,
        yes: args.yes,
        no_input: args.no_input,
    })
}

/// Confirm a destructive action when running interactively unless `--yes` is passed.
/// If `--no-input` is set without `--yes`, fails cleanly with a guidance error.
pub fn confirm_action(conn: &ResolvedConnection, prompt: &str) -> Result<()> {
    if conn.yes {
        return Ok(());
    }
    if conn.no_input {
        return Err(anyhow!(
            "Confirmation required for '{prompt}' (pass --yes to confirm in unattended mode)"
        ));
    }
    if !io::stdin().is_terminal() {
        return Err(anyhow!(
            "Confirmation required for '{prompt}' (stdin is not a TTY; pass --yes to confirm)"
        ));
    }
    eprint!("{prompt} [y/N]: ");
    let _ = io::stderr().flush();
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    if matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        Ok(())
    } else {
        Err(anyhow!("Operation cancelled"))
    }
}

pub async fn run_config_cmd(args: &CtlArgs, cmd: ConfigCmd) -> Result<CtlOutput> {
    let config_path = args.config_file.clone().unwrap_or_else(default_config_path);
    let mut cfg = load_config_file(&config_path)?;

    match cmd {
        ConfigCmd::Init {
            name,
            server_url,
            key,
            activate,
        } => {
            let pname = name.trim();
            if pname.is_empty() {
                return Err(anyhow!("Profile name cannot be empty"));
            }
            let server = server_url
                .or_else(|| args.server.clone())
                .unwrap_or_else(|| "http://127.0.0.1:8484".to_string());
            let server = parse_server_url(&server)?.to_string();
            let api_key = key.or_else(|| args.api_key.clone());
            let entry = ProfileConfig {
                server: Some(server.clone()),
                api_key: api_key.clone(),
                session_token: args.token.clone(),
                username: None,
                timeout_secs: args.timeout,
                output: args.output,
            };
            cfg.profiles.insert(pname.to_string(), entry);
            if activate || cfg.active_profile.is_none() {
                cfg.active_profile = Some(pname.to_string());
            }
            save_config_file(&config_path, &cfg)?;
            Ok(CtlOutput {
                json: json!({
                    "profile": pname,
                    "active": cfg.active_profile.as_deref() == Some(pname),
                    "server": server,
                    "apiKey": redact_secret(api_key.as_deref()),
                    "configFile": config_path.display().to_string(),
                }),
                human: format!(
                    "Initialized profile '{}' -> {} (config: {})",
                    pname,
                    server,
                    config_path.display()
                ),
            })
        }
        ConfigCmd::Show => {
            let conn = resolve_connection(args)?;
            let active_in_file = cfg.active_profile.as_deref();
            let j = json!({
                "configFile": conn.config_path.display().to_string(),
                "profile": conn.profile_name,
                "activeProfile": active_in_file,
                "server": conn.server,
                "hasApiKey": conn.api_key.is_some(),
                "apiKey": redact_secret(conn.api_key.as_deref()),
                "hasSessionToken": conn.session_token.is_some(),
                "sessionToken": redact_secret(conn.session_token.as_deref()),
                "timeoutSecs": conn.timeout_secs,
                "output": conn.output.as_str(),
            });
            let human = [
                format!("Config file   : {}", conn.config_path.display()),
                format!("Profile       : {}", conn.profile_name),
                format!("Server        : {}", conn.server),
                format!(
                    "API Key       : {}",
                    redact_secret(conn.api_key.as_deref()).unwrap_or_else(|| "(none)".into())
                ),
                format!(
                    "Session Token : {}",
                    redact_secret(conn.session_token.as_deref()).unwrap_or_else(|| "(none)".into())
                ),
                format!("Timeout       : {}s", conn.timeout_secs),
                format!("Output        : {}", conn.output.as_str()),
            ]
            .join("\n");
            Ok(CtlOutput { json: j, human })
        }
        ConfigCmd::List => {
            let active = cfg.active_profile.as_deref().unwrap_or("");
            let profiles: Vec<Value> = cfg
                .profiles
                .iter()
                .map(|(name, p)| {
                    json!({
                        "name": name,
                        "active": name == active,
                        "server": p.server,
                        "hasApiKey": p.api_key.is_some(),
                        "hasSessionToken": p.session_token.is_some(),
                        "username": p.username,
                        "timeoutSecs": p.timeout_secs,
                    })
                })
                .collect();
            let human = if profiles.is_empty() {
                format!("No saved profiles in {}", config_path.display())
            } else {
                let mut lines = vec!["ACTIVE  PROFILE          SERVER".to_string()];
                for (name, p) in &cfg.profiles {
                    let mark = if name == active { "*" } else { " " };
                    lines.push(format!(
                        "{mark}       {:<15}  {}",
                        name,
                        p.server.as_deref().unwrap_or("http://127.0.0.1:8484")
                    ));
                }
                lines.join("\n")
            };
            Ok(CtlOutput {
                json: json!({
                    "configFile": config_path.display().to_string(),
                    "activeProfile": cfg.active_profile,
                    "profiles": profiles,
                }),
                human,
            })
        }
        ConfigCmd::Use {
            name,
            create,
            server_url,
        } => {
            let pname = name.trim();
            if !cfg.profiles.contains_key(pname) {
                if !create {
                    return Err(anyhow!(
                        "Profile '{pname}' does not exist (pass --create to create it)"
                    ));
                }
                let mut profile = ProfileConfig::default();
                set_profile_server(
                    &mut profile,
                    Some(
                        server_url
                            .or_else(|| args.server.clone())
                            .unwrap_or_else(|| DEFAULT_SERVER.into()),
                    ),
                )?;
                cfg.profiles.insert(pname.to_string(), profile);
            }
            cfg.active_profile = Some(pname.to_string());
            save_config_file(&config_path, &cfg)?;
            Ok(CtlOutput {
                json: json!({
                    "activeProfile": pname,
                    "configFile": config_path.display().to_string(),
                }),
                human: format!("Switched active profile to '{pname}'"),
            })
        }
        ConfigCmd::Delete { name } => {
            let pname = name.trim();
            if !cfg.profiles.contains_key(pname) {
                return Err(anyhow!("Profile '{pname}' not found"));
            }
            let conn = resolve_connection(args).unwrap_or(ResolvedConnection {
                ca_cert: args.ca_cert.clone(),
                config_path: config_path.clone(),
                profile_name: pname.to_string(),
                server: "http://127.0.0.1:8484".into(),
                api_key: None,
                session_token: None,
                timeout_secs: 30,
                output: OutputFormat::Human,
                verbose: args.verbose,
                yes: args.yes,
                no_input: args.no_input,
            });
            confirm_action(&conn, &format!("Delete profile '{pname}'?"))?;
            cfg.profiles.remove(pname);
            if cfg.active_profile.as_deref() == Some(pname) {
                cfg.active_profile = cfg.profiles.keys().next().cloned();
            }
            save_config_file(&config_path, &cfg)?;
            Ok(CtlOutput {
                json: json!({
                    "deleted": true,
                    "profile": pname,
                    "activeProfile": cfg.active_profile,
                }),
                human: format!("Deleted profile '{pname}'"),
            })
        }
        ConfigCmd::Set { key, value } => {
            let target_profile = args
                .profile
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| cfg.active_profile.clone())
                .unwrap_or_else(|| "default".to_string());
            let entry = cfg.profiles.entry(target_profile.clone()).or_default();
            let k = key.trim().to_ascii_lowercase();
            let display_val: Value;
            match k.as_str() {
                "server" | "server_url" | "url" => {
                    set_profile_server(entry, Some(value))?;
                    display_val = json!(entry.server);
                }
                "api-key" | "api_key" | "apikey" => {
                    entry.api_key = Some(value.trim().to_string());
                    display_val = json!(redact_secret(entry.api_key.as_deref()));
                }
                "token" | "session-token" | "session_token" => {
                    entry.session_token = Some(value.trim().to_string());
                    display_val = json!(redact_secret(entry.session_token.as_deref()));
                }
                "timeout" | "timeout-secs" | "timeout_secs" => {
                    let secs: u64 = value
                        .trim()
                        .parse()
                        .map_err(|_| anyhow!("timeout must be a positive integer"))?;
                    entry.timeout_secs = Some(secs.max(1));
                    display_val = json!(entry.timeout_secs);
                }
                "output" => {
                    let fmt = OutputFormat::parse_str(&value)?;
                    entry.output = Some(fmt);
                    display_val = json!(fmt.as_str());
                }
                "username" => {
                    entry.username = Some(value.trim().to_string());
                    display_val = json!(entry.username);
                }
                other => {
                    return Err(anyhow!(
                        "Unknown profile property '{other}' (expected server, api-key, token, timeout, output, or username)"
                    ));
                }
            }
            if cfg.active_profile.is_none() {
                cfg.active_profile = Some(target_profile.clone());
            }
            save_config_file(&config_path, &cfg)?;
            Ok(CtlOutput {
                json: json!({
                    "profile": target_profile,
                    "key": k,
                    "value": display_val,
                }),
                human: format!("Updated {target_profile}.{k}"),
            })
        }
        ConfigCmd::Unset { key } => {
            let target_profile = args
                .profile
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| cfg.active_profile.clone())
                .unwrap_or_else(|| "default".to_string());
            let entry = cfg
                .profiles
                .get_mut(&target_profile)
                .ok_or_else(|| anyhow!("Profile '{target_profile}' not found"))?;
            let k = key.trim().to_ascii_lowercase();
            match k.as_str() {
                "server" | "server_url" | "url" => set_profile_server(entry, None)?,
                "api-key" | "api_key" | "apikey" => entry.api_key = None,
                "token" | "session-token" | "session_token" => entry.session_token = None,
                "timeout" | "timeout-secs" | "timeout_secs" => entry.timeout_secs = None,
                "output" => entry.output = None,
                "username" => entry.username = None,
                other => {
                    return Err(anyhow!(
                        "Unknown profile property '{other}' (expected server, api-key, token, timeout, output, or username)"
                    ));
                }
            }
            save_config_file(&config_path, &cfg)?;
            Ok(CtlOutput {
                json: json!({
                    "profile": target_profile,
                    "unset": k,
                }),
                human: format!("Cleared {target_profile}.{k}"),
            })
        }
        ConfigCmd::Login {
            username,
            password,
            password_stdin,
        } => {
            let conn = resolve_connection(args)?;
            let pw = if password_stdin {
                let mut buf = String::new();
                io::stdin().read_to_string(&mut buf)?;
                buf.trim_end_matches(['\r', '\n']).to_string()
            } else if let Some(p) = password {
                p
            } else {
                return Err(anyhow!(
                    "Provide --password, --password-stdin, or HELM_PASSWORD to log in"
                ));
            };

            let client = HelmCtlClient::from_connection(&conn)?;
            let session_tok = client.login_session(&username, &pw).await?;
            let mut cfg = load_config_file(&config_path)?;
            let entry = cfg.profiles.entry(conn.profile_name.clone()).or_default();
            set_profile_server(entry, Some(conn.server.clone()))?;
            entry.username = Some(username.clone());
            entry.session_token = Some(session_tok.clone());
            if cfg.active_profile.is_none() {
                cfg.active_profile = Some(conn.profile_name.clone());
            }
            save_config_file(&config_path, &cfg)?;
            Ok(CtlOutput {
                json: json!({
                    "loggedIn": true,
                    "profile": conn.profile_name,
                    "server": conn.server,
                    "username": username,
                    "sessionToken": redact_secret(Some(&session_tok)),
                }),
                human: format!(
                    "Logged in as '{}' on {} (saved to profile '{}')",
                    username, conn.server, conn.profile_name
                ),
            })
        }
        ConfigCmd::Logout => {
            let conn = resolve_connection(args)?;
            let mut revoked = None;
            if let Some(entry) = cfg.profiles.get(&conn.profile_name) {
                if let Some(token) = &entry.session_token {
                    let stored_server = entry.server.as_deref().unwrap_or(DEFAULT_SERVER);
                    let result = async {
                        let client = HelmCtlClient::new_with_options(
                            stored_server,
                            None,
                            Some(token.clone()),
                            conn.timeout_secs,
                            true,
                            conn.verbose,
                            conn.ca_cert.as_deref(),
                        )?;
                        client
                            .request_json(
                                reqwest::Method::POST,
                                &["api", "v1", "auth", "logout"],
                                &[],
                                None,
                            )
                            .await
                    }
                    .await;
                    revoked = Some(result.is_ok());

                    let mut current = load_config_file(&config_path)?;
                    if let Some(current_entry) = current.profiles.get_mut(&conn.profile_name) {
                        if current_entry.server == entry.server
                            && current_entry.session_token.as_deref() == Some(token)
                        {
                            current_entry.session_token = None;
                            save_config_file(&config_path, &current)?;
                        }
                    }
                }
            }
            Ok(CtlOutput {
                json: json!({
                    "loggedOut": true,
                    "profile": conn.profile_name,
                    "sessionRevoked": revoked,
                }),
                human: format!(
                    "Cleared stored session for profile '{}'{}",
                    conn.profile_name,
                    if revoked == Some(false) { " (server revocation could not be confirmed)" } else { "" },
                ),
            })
        }
    }
}

// ─── Output Formatters (Human, Table, JSON, YAML) ────────────────────────────

pub fn format_output(out: &CtlOutput, fmt: OutputFormat) -> Result<String> {
    match fmt {
        OutputFormat::Human => Ok(out.human.clone()),
        OutputFormat::Json => Ok(serde_json::to_string_pretty(&out.json)?),
        OutputFormat::Yaml => Ok(to_yaml_string(&out.json, 0)),
        OutputFormat::Table => Ok(to_table_string(&out.json, &out.human)),
    }
}

fn yaml_scalar(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => {
            if s.is_empty()
                || s.contains([':', '\n', '#', '"', '\'', '{', '}', '[', ']'])
                || s.starts_with([' ', '-', '?', '!', '*', '&', '%', '@'])
                || matches!(s.as_str(), "true" | "false" | "null" | "yes" | "no")
                || s.parse::<f64>().is_ok()
            {
                serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\""))
            } else {
                s.clone()
            }
        }
        _ => serde_json::to_string(v).unwrap_or_default(),
    }
}

pub fn to_yaml_string(v: &Value, indent: usize) -> String {
    let pad = " ".repeat(indent);
    match v {
        Value::Object(map) => {
            if map.is_empty() {
                return format!("{pad}{{}}");
            }
            let mut lines = Vec::new();
            for (k, val) in map {
                match val {
                    Value::Object(sub) if !sub.is_empty() => {
                        lines.push(format!("{pad}{k}:"));
                        lines.push(to_yaml_string(val, indent + 2));
                    }
                    Value::Array(arr) if !arr.is_empty() => {
                        lines.push(format!("{pad}{k}:"));
                        lines.push(to_yaml_string(val, indent + 2));
                    }
                    _ => {
                        lines.push(format!("{pad}{k}: {}", yaml_scalar(val)));
                    }
                }
            }
            lines.join("\n")
        }
        Value::Array(arr) => {
            if arr.is_empty() {
                return format!("{pad}[]");
            }
            let mut lines = Vec::new();
            for item in arr {
                match item {
                    Value::Object(map) if !map.is_empty() => {
                        let mut iter = map.iter();
                        if let Some((first_k, first_v)) = iter.next() {
                            match first_v {
                                Value::Object(s) if !s.is_empty() => {
                                    lines.push(format!("{pad}- {first_k}:"));
                                    lines.push(to_yaml_string(first_v, indent + 4));
                                }
                                Value::Array(a) if !a.is_empty() => {
                                    lines.push(format!("{pad}- {first_k}:"));
                                    lines.push(to_yaml_string(first_v, indent + 4));
                                }
                                _ => {
                                    lines.push(format!(
                                        "{pad}- {first_k}: {}",
                                        yaml_scalar(first_v)
                                    ));
                                }
                            }
                        }
                        for (k, val) in iter {
                            let sub_pad = " ".repeat(indent + 2);
                            match val {
                                Value::Object(s) if !s.is_empty() => {
                                    lines.push(format!("{sub_pad}{k}:"));
                                    lines.push(to_yaml_string(val, indent + 4));
                                }
                                Value::Array(a) if !a.is_empty() => {
                                    lines.push(format!("{sub_pad}{k}:"));
                                    lines.push(to_yaml_string(val, indent + 4));
                                }
                                _ => {
                                    lines.push(format!("{sub_pad}{k}: {}", yaml_scalar(val)));
                                }
                            }
                        }
                    }
                    _ => {
                        lines.push(format!("{pad}- {}", yaml_scalar(item)));
                    }
                }
            }
            lines.join("\n")
        }
        _ => format!("{pad}{}", yaml_scalar(v)),
    }
}

fn cell_str(v: &Value) -> String {
    match v {
        Value::Null => "-".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.replace('\n', " "),
        Value::Array(a) => format!("[{} items]", a.len()),
        Value::Object(m) => format!("{{{} keys}}", m.len()),
    }
}

pub fn to_table_string(v: &Value, fallback_human: &str) -> String {
    if let Value::Array(arr) = v {
        if let Some(Value::Object(_)) = arr.first() {
            return render_object_array_table(arr);
        }
    }
    if let Value::Object(map) = v {
        // If object wraps a primary array field (e.g. items/records/operations/collections/profiles/settings), render that table
        for candidate in [
            "items",
            "records",
            "operations",
            "collections",
            "profiles",
            "settings",
            "servers",
            "tools",
            "results",
        ] {
            if let Some(Value::Array(arr)) = map.get(candidate) {
                if !arr.is_empty() && arr.first().is_some_and(|x| x.is_object()) {
                    return render_object_array_table(arr);
                }
            }
        }
        // Key-value table
        let mut rows: Vec<(String, String)> = map
            .iter()
            .map(|(k, val)| (k.clone(), cell_str(val)))
            .collect();
        if rows.is_empty() {
            return fallback_human.to_string();
        }
        let k_w = rows.iter().map(|(k, _)| k.len()).max().unwrap_or(3).max(3);
        let mut out = vec![
            format!("{:<width$}  VALUE", "KEY", width = k_w),
            format!("{}  -----", "-".repeat(k_w)),
        ];
        for (k, val) in rows.drain(..) {
            out.push(format!("{:<width$}  {}", k, val, width = k_w));
        }
        return out.join("\n");
    }
    fallback_human.to_string()
}

fn render_object_array_table(arr: &[Value]) -> String {
    let mut cols: Vec<String> = Vec::new();
    for item in arr {
        if let Value::Object(map) = item {
            for k in map.keys() {
                if !cols.contains(k) && cols.len() < 8 {
                    cols.push(k.clone());
                }
            }
        }
    }
    if cols.is_empty() {
        return String::new();
    }
    let mut widths: Vec<usize> = cols.iter().map(|c| c.len()).collect();
    let mut rows: Vec<Vec<String>> = Vec::with_capacity(arr.len());
    for item in arr {
        let mut row = Vec::with_capacity(cols.len());
        for (idx, col) in cols.iter().enumerate() {
            let text = item
                .get(col)
                .map(cell_str)
                .unwrap_or_else(|| "-".into());
            let truncated: String = text.chars().take(48).collect();
            widths[idx] = widths[idx].max(truncated.len());
            row.push(truncated);
        }
        rows.push(row);
    }
    let header = cols
        .iter()
        .enumerate()
        .map(|(i, c)| format!("{:<w$}", c.to_ascii_uppercase(), w = widths[i]))
        .collect::<Vec<_>>()
        .join("  ");
    let sep = widths
        .iter()
        .map(|w| "-".repeat(*w))
        .collect::<Vec<_>>()
        .join("  ");
    let mut lines = vec![header, sep];
    for row in rows {
        let line = row
            .iter()
            .enumerate()
            .map(|(i, cell)| format!("{:<w$}", cell, w = widths[i]))
            .collect::<Vec<_>>()
            .join("  ");
        lines.push(line);
    }
    lines.join("\n")
}
