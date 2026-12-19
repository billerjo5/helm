use std::net::IpAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::Args;
use helm_core::ToolOverrides;
use serde::{Deserialize, Serialize};

#[derive(Args, Debug, Clone, Default)]
pub struct ToolPathArgs {
    /// Override FFmpeg executable path
    #[arg(long, env = "HELM_FFMPEG_PATH")]
    pub ffmpeg_path: Option<String>,
    /// Override FFprobe executable path
    #[arg(long, env = "HELM_FFPROBE_PATH")]
    pub ffprobe_path: Option<String>,
    /// Override HandBrakeCLI executable path
    #[arg(long, env = "HELM_HANDBRAKE_PATH")]
    pub handbrake_path: Option<String>,
    /// Override mkvpropedit executable path
    #[arg(long, env = "HELM_MKVPROPEDIT_PATH")]
    pub mkvpropedit_path: Option<String>,
    /// Override mkvmerge executable path
    #[arg(long, env = "HELM_MKVMERGE_PATH")]
    pub mkvmerge_path: Option<String>,
    /// Override CCExtractor executable path
    #[arg(long, env = "HELM_CCEXTRACTOR_PATH")]
    pub ccextractor_path: Option<String>,
}

impl ToolPathArgs {
    pub fn to_overrides(&self) -> ToolOverrides {
        ToolOverrides {
            ffmpeg: self.ffmpeg_path.clone(),
            ffprobe: self.ffprobe_path.clone(),
            handbrake: self.handbrake_path.clone(),
            mkvpropedit: self.mkvpropedit_path.clone(),
            mkvmerge: self.mkvmerge_path.clone(),
            ccextractor: self.ccextractor_path.clone(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HelmConfigFile {
    pub home_dir: Option<PathBuf>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub ui_port: Option<u16>,
    pub base_path: Option<String>,
    pub data_dir: Option<PathBuf>,
    pub logs_dir: Option<PathBuf>,
    pub cache_dir: Option<PathBuf>,
    pub updates_dir: Option<PathBuf>,
    pub web_dir: Option<PathBuf>,
    pub internal_worker: Option<bool>,
    pub in_container: Option<bool>,
    pub container_role: Option<String>,
    pub open_browser: Option<bool>,
    pub update_index_url: Option<String>,

    // Node-specific fields (also supported flat at root for simple node config files)
    #[serde(alias = "serverUrl")]
    pub server: Option<String>,
    pub server_ip: Option<IpAddr>,
    pub server_port: Option<u16>,
    #[serde(alias = "nodeName")]
    pub name: Option<String>,
    pub storage_mode: Option<String>,
    pub log_file: Option<PathBuf>,
    pub ca_cert: Option<PathBuf>,

    // Tool overrides (either nested `tools` object or flat `*Path` aliases)
    pub tools: ToolOverrides,
    pub ffmpeg_path: Option<String>,
    pub ffprobe_path: Option<String>,
    pub handbrake_path: Option<String>,
    pub mkvpropedit_path: Option<String>,
    pub mkvmerge_path: Option<String>,
    pub ccextractor_path: Option<String>,

    // Optional nested server/node overrides for unified config files
    pub server_config: Option<Box<HelmConfigFile>>,
    pub node_config: Option<Box<HelmConfigFile>>,
}

impl HelmConfigFile {
    pub fn tool_overrides(&self) -> ToolOverrides {
        let flat = ToolOverrides {
            ffmpeg: self.ffmpeg_path.clone(),
            ffprobe: self.ffprobe_path.clone(),
            handbrake: self.handbrake_path.clone(),
            mkvpropedit: self.mkvpropedit_path.clone(),
            mkvmerge: self.mkvmerge_path.clone(),
            ccextractor: self.ccextractor_path.clone(),
        };
        flat.merge_over(&self.tools)
    }

    pub fn merged_server_section(&self) -> HelmConfigFile {
        match &self.server_config {
            Some(sub) => merge_file_section(sub, self),
            None => self.clone(),
        }
    }

    pub fn merged_node_section(&self) -> HelmConfigFile {
        match &self.node_config {
            Some(sub) => merge_file_section(sub, self),
            None => self.clone(),
        }
    }
}

fn merge_file_section(high: &HelmConfigFile, low: &HelmConfigFile) -> HelmConfigFile {
    HelmConfigFile {
        home_dir: high.home_dir.clone().or_else(|| low.home_dir.clone()),
        host: high.host.clone().or_else(|| low.host.clone()),
        port: high.port.or(low.port),
        ui_port: high.ui_port.or(low.ui_port),
        base_path: high.base_path.clone().or_else(|| low.base_path.clone()),
        data_dir: high.data_dir.clone().or_else(|| low.data_dir.clone()),
        logs_dir: high.logs_dir.clone().or_else(|| low.logs_dir.clone()),
        cache_dir: high.cache_dir.clone().or_else(|| low.cache_dir.clone()),
        updates_dir: high.updates_dir.clone().or_else(|| low.updates_dir.clone()),
        web_dir: high.web_dir.clone().or_else(|| low.web_dir.clone()),
        internal_worker: high.internal_worker.or(low.internal_worker),
        in_container: high.in_container.or(low.in_container),
        container_role: high
            .container_role
            .clone()
            .or_else(|| low.container_role.clone()),
        open_browser: high.open_browser.or(low.open_browser),
        update_index_url: high
            .update_index_url
            .clone()
            .or_else(|| low.update_index_url.clone()),
        server: high.server.clone().or_else(|| low.server.clone()),
        server_ip: high.server_ip.or(low.server_ip),
        server_port: high.server_port.or(low.server_port),
        name: high.name.clone().or_else(|| low.name.clone()),
        storage_mode: high
            .storage_mode
            .clone()
            .or_else(|| low.storage_mode.clone()),
        log_file: high.log_file.clone().or_else(|| low.log_file.clone()),
        ca_cert: high.ca_cert.clone().or_else(|| low.ca_cert.clone()),
        tools: high.tool_overrides().merge_over(&low.tool_overrides()),
        ffmpeg_path: None,
        ffprobe_path: None,
        handbrake_path: None,
        mkvpropedit_path: None,
        mkvmerge_path: None,
        ccextractor_path: None,
        server_config: None,
        node_config: None,
    }
}

/// Load a JSON configuration file from an explicit path (error if missing) or implicitly from
/// `<home>/config.json` (ignored if absent).
pub fn load_config_file(
    explicit_path: Option<&Path>,
    home_dir: Option<&Path>,
) -> Result<(Option<PathBuf>, HelmConfigFile)> {
    if let Some(path) = explicit_path {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("Reading Helm config file {}", path.display()))?;
        let parsed: HelmConfigFile = serde_json::from_str(&raw)
            .with_context(|| format!("Parsing Helm config JSON {}", path.display()))?;
        return Ok((Some(path.to_path_buf()), parsed));
    }

    if let Some(home) = home_dir {
        let candidate = home.join("config.json");
        if candidate.is_file() {
            let raw = std::fs::read_to_string(&candidate)
                .with_context(|| format!("Reading Helm config file {}", candidate.display()))?;
            let parsed: HelmConfigFile = serde_json::from_str(&raw)
                .with_context(|| format!("Parsing Helm config JSON {}", candidate.display()))?;
            return Ok((Some(candidate), parsed));
        }
    }

    Ok((None, HelmConfigFile::default()))
}

#[derive(Debug, Clone)]
pub struct ServerCliInput {
    pub home: Option<PathBuf>,
    pub config: Option<PathBuf>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub ui_port: Option<u16>,
    pub base_path: Option<String>,
    pub data_dir: Option<PathBuf>,
    pub logs_dir: Option<PathBuf>,
    pub cache_dir: Option<PathBuf>,
    pub web_dir: Option<PathBuf>,
    pub no_internal_worker: bool,
    pub internal_worker: Option<bool>,
    pub in_container: Option<bool>,
    pub container_role: Option<String>,
    pub open_browser: Option<bool>,
    pub update_index_url: Option<String>,
    pub tools: ToolOverrides,
}

pub fn resolve_server_config(input: ServerCliInput) -> Result<helm_server::ServerConfig> {
    let (loaded_path, raw_file) =
        load_config_file(input.config.as_deref(), input.home.as_deref())?;
    let file = raw_file.merged_server_section();
    let file_tools = file.tool_overrides();

    let home_dir = input.home.or(file.home_dir);
    let data_dir = input
        .data_dir
        .or(file.data_dir)
        .or_else(|| home_dir.as_ref().map(|h| h.join("data")))
        .unwrap_or_else(|| PathBuf::from("./data"));
    let effective_home = home_dir.unwrap_or_else(|| data_dir.clone());
    let logs_dir = input
        .logs_dir
        .or(file.logs_dir)
        .or_else(|| Some(effective_home.join("logs")));
    let cache_dir = input
        .cache_dir
        .or(file.cache_dir)
        .or_else(|| Some(effective_home.join("cache")));
    let updates_dir = file
        .updates_dir
        .or_else(|| Some(effective_home.join("updates")));

    let host = input
        .host
        .or(file.host)
        .unwrap_or_else(|| "0.0.0.0".to_string());
    let port = input.port.or(file.port).unwrap_or(8484);
    let ui_port = input.ui_port.or(file.ui_port);
    let base_path = helm_server::runtime::normalize_base_path(
        input
            .base_path
            .as_deref()
            .or(file.base_path.as_deref())
            .unwrap_or(""),
    )?;

    let internal_worker = if input.no_internal_worker {
        false
    } else if let Some(val) = input.internal_worker {
        val
    } else if let Some(val) = file.internal_worker {
        val
    } else {
        true
    };

    let in_container = input
        .in_container
        .or(file.in_container)
        .unwrap_or(false);
    let container_role = input.container_role.or(file.container_role);
    let open_browser = input.open_browser.or(file.open_browser).unwrap_or(false);
    let update_index_url = input.update_index_url.or(file.update_index_url);
    let tools = input.tools.merge_over(&file_tools);

    let web_dir = input.web_dir.or(file.web_dir).or_else(|| {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            if let Some(exe_dir) = exe.parent() {
                candidates.push(exe_dir.join("web"));
                candidates.push(exe_dir.join("web").join("dist"));
            }
        }
        candidates.push(PathBuf::from("./web/dist"));
        candidates.push(PathBuf::from("./web"));
        candidates.push(PathBuf::from("/usr/local/share/helm/web"));
        candidates
            .into_iter()
            .find(|p| p.join("index.html").exists())
    });

    Ok(helm_server::ServerConfig {
        host,
        port,
        ui_port,
        base_path,
        home_dir: Some(effective_home),
        config_file: loaded_path,
        data_dir,
        logs_dir,
        cache_dir,
        updates_dir,
        web_dir,
        internal_worker,
        in_container,
        container_role,
        open_browser,
        update_index_url,
        tools,
    })
}

#[derive(Debug, Clone)]
pub struct NodeCliInput {
    pub home: Option<PathBuf>,
    pub config: Option<PathBuf>,
    pub server: Option<String>,
    pub server_ip: Option<IpAddr>,
    pub server_port: Option<u16>,
    pub token: Option<String>,
    pub name: Option<String>,
    pub storage_mode: Option<String>,
    pub data_dir: Option<PathBuf>,
    pub cache_dir: Option<PathBuf>,
    pub log_file: Option<PathBuf>,
    pub ca_cert: Option<PathBuf>,
    pub in_container: Option<bool>,
    pub tools: ToolOverrides,
}

#[derive(Debug, Clone)]
pub struct ResolvedNodeCli {
    pub config_file: Option<PathBuf>,
    pub home_dir: PathBuf,
    pub server: Option<String>,
    pub server_ip: Option<IpAddr>,
    pub server_port: Option<u16>,
    pub token: Option<String>,
    pub name: Option<String>,
    pub storage_mode: String,
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub log_file: Option<PathBuf>,
    pub ca_cert: Option<PathBuf>,
    pub in_container: bool,
    pub tools: ToolOverrides,
}

pub fn resolve_node_config(input: NodeCliInput) -> Result<ResolvedNodeCli> {
    let (loaded_path, raw_file) =
        load_config_file(input.config.as_deref(), input.home.as_deref())?;
    let file = raw_file.merged_node_section();
    let file_tools = file.tool_overrides();

    let home_dir = input.home.or(file.home_dir);
    let data_dir = input
        .data_dir
        .or(file.data_dir)
        .or_else(|| home_dir.as_ref().map(|h| h.join("data")))
        .unwrap_or_else(|| PathBuf::from("./helm-node-data"));
    let effective_home = home_dir.unwrap_or_else(|| data_dir.clone());
    let cache_dir = input
        .cache_dir
        .or(file.cache_dir)
        .unwrap_or_else(|| data_dir.join("cache"));

    // Respect explicit CLI/env server vs file server without triggering mutually-exclusive conflict
    let (server, server_ip, server_port) = if input.server.is_some() {
        (input.server, None, None)
    } else if input.server_ip.is_some() {
        (None, input.server_ip, input.server_port.or(file.server_port))
    } else if file.server.is_some() {
        (file.server, None, None)
    } else {
        (None, file.server_ip, input.server_port.or(file.server_port))
    };

    Ok(ResolvedNodeCli {
        config_file: loaded_path,
        home_dir: effective_home,
        server,
        server_ip,
        server_port,
        token: input.token,
        name: input.name.or(file.name),
        storage_mode: input
            .storage_mode
            .or(file.storage_mode)
            .unwrap_or_else(|| "relay".to_string()),
        data_dir,
        cache_dir,
        log_file: input.log_file.or(file.log_file),
        ca_cert: input.ca_cert.or(file.ca_cert),
        in_container: input
            .in_container
            .or(file.in_container)
            .unwrap_or(false),
        tools: input.tools.merge_over(&file_tools),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_file_values_load_and_cli_env_override_takes_strict_precedence() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("helm-home");
        std::fs::create_dir_all(&home).unwrap();
        let cfg_path = home.join("config.json");
        std::fs::write(
            &cfg_path,
            serde_json::json!({
                "host": "127.0.0.1",
                "port": 9001,
                "uiPort": 9002,
                "basePath": "/media/tools",
                "internalWorker": false,
                "name": "file-node",
                "server": "http://127.0.0.1:9001",
                "cacheDir": dir.path().join("file-cache"),
                "tools": {
                    "ffmpeg": "/opt/file/ffmpeg",
                    "ccextractor": "/opt/file/ccextractor"
                }
            })
            .to_string(),
        )
        .unwrap();

        // 1. Auto-discovered from --home without overrides
        let srv_from_file = resolve_server_config(ServerCliInput {
            home: Some(home.clone()),
            config: None,
            host: None,
            port: None,
            ui_port: None,
            base_path: None,
            data_dir: None,
            logs_dir: None,
            cache_dir: None,
            web_dir: None,
            no_internal_worker: false,
            internal_worker: None,
            in_container: None,
            container_role: None,
            open_browser: None,
            update_index_url: None,
            tools: ToolOverrides::default(),
        })
        .unwrap();
        assert_eq!(srv_from_file.host, "127.0.0.1");
        assert_eq!(srv_from_file.port, 9001);
        assert_eq!(srv_from_file.ui_port, Some(9002));
        assert_eq!(srv_from_file.base_path, "/media/tools");
        assert!(!srv_from_file.internal_worker);
        assert_eq!(srv_from_file.data_dir, home.join("data"));
        assert_eq!(srv_from_file.logs_dir, Some(home.join("logs")));
        assert_eq!(srv_from_file.tools.ffmpeg.as_deref(), Some("/opt/file/ffmpeg"));
        assert_eq!(
            srv_from_file.tools.ccextractor.as_deref(),
            Some("/opt/file/ccextractor")
        );

        // 2. CLI/env overrides beat config file cleanly (`WRK-024`)
        let srv_overridden = resolve_server_config(ServerCliInput {
            home: Some(home.clone()),
            config: Some(cfg_path.clone()),
            host: Some("::1".into()),
            port: Some(9111),
            ui_port: None,
            base_path: Some("/custom".into()),
            data_dir: None,
            logs_dir: None,
            cache_dir: None,
            web_dir: None,
            no_internal_worker: false,
            internal_worker: Some(true),
            in_container: Some(true),
            container_role: Some("server".into()),
            open_browser: Some(true),
            update_index_url: None,
            tools: ToolOverrides {
                ffmpeg: Some("/opt/env/ffmpeg".into()),
                ..Default::default()
            },
        })
        .unwrap();
        assert_eq!(srv_overridden.host, "::1");
        assert_eq!(srv_overridden.port, 9111);
        assert_eq!(srv_overridden.ui_port, Some(9002)); // still inherited from file
        assert_eq!(srv_overridden.base_path, "/custom");
        assert!(srv_overridden.internal_worker);
        assert!(srv_overridden.in_container);
        assert!(srv_overridden.open_browser);
        assert_eq!(srv_overridden.tools.ffmpeg.as_deref(), Some("/opt/env/ffmpeg"));
        assert_eq!(
            srv_overridden.tools.ccextractor.as_deref(),
            Some("/opt/file/ccextractor")
        );

        // 3. Node config file only (`WRK-023`) + env/CLI override (`WRK-024`)
        let node_from_file = resolve_node_config(NodeCliInput {
            home: Some(home.clone()),
            config: None,
            server: None,
            server_ip: None,
            server_port: None,
            token: None,
            name: None,
            storage_mode: None,
            data_dir: None,
            cache_dir: None,
            log_file: None,
            ca_cert: None,
            in_container: None,
            tools: ToolOverrides::default(),
        })
        .unwrap();
        assert_eq!(node_from_file.name.as_deref(), Some("file-node"));
        assert_eq!(node_from_file.server.as_deref(), Some("http://127.0.0.1:9001"));
        assert_eq!(node_from_file.cache_dir, dir.path().join("file-cache"));

        let node_overridden = resolve_node_config(NodeCliInput {
            home: Some(home),
            config: Some(cfg_path),
            server: Some("https://override.local:8484".into()),
            server_ip: None,
            server_port: None,
            token: None,
            name: Some("env-node".into()),
            storage_mode: Some("direct".into()),
            data_dir: None,
            cache_dir: None,
            log_file: None,
            ca_cert: None,
            in_container: None,
            tools: ToolOverrides::default(),
        })
        .unwrap();
        assert_eq!(node_overridden.name.as_deref(), Some("env-node"));
        assert_eq!(
            node_overridden.server.as_deref(),
            Some("https://override.local:8484")
        );
        assert_eq!(node_overridden.storage_mode, "direct");
    }
}
