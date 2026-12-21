use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use anyhow::{anyhow, Context, Result};
use axum::extract::State;
use axum::Json;
use helm_core::ToolOverrides;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::sync::{watch, Notify};
use tracing::warn;

use crate::{ApiResult, AppState};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestartRequest {
    pub reason: String,
    pub target_binary: Option<PathBuf>,
    pub target_web_dir: Option<PathBuf>,
    pub requested_at: String,
}

#[derive(Debug)]
pub struct RuntimeContext {
    pub host: String,
    pub port: u16,
    pub ui_port: Option<u16>,
    pub base_path: String,
    pub home_dir: PathBuf,
    pub config_file: Option<PathBuf>,
    pub data_dir: PathBuf,
    pub logs_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub updates_dir: PathBuf,
    pub internal_worker: bool,
    pub in_container: bool,
    pub container_role: Option<String>,
    pub update_index_url: Option<String>,
    pub tools: ToolOverrides,
    pub restart_tx: watch::Sender<Option<RestartRequest>>,
    pub updater_lock: tokio::sync::Mutex<()>,
    pub ui_restart_notify: Arc<Notify>,
    pub ui_restart_count: Arc<AtomicU64>,
}

impl RuntimeContext {
    pub fn for_tests(data_dir: &Path) -> Arc<Self> {
        let (restart_tx, _) = watch::channel(None);
        Arc::new(Self {
            host: "127.0.0.1".to_string(),
            port: 8484,
            ui_port: None,
            base_path: String::new(),
            home_dir: data_dir.to_path_buf(),
            config_file: None,
            data_dir: data_dir.to_path_buf(),
            logs_dir: data_dir.join("logs"),
            cache_dir: data_dir.join("cache"),
            updates_dir: data_dir.join("updates"),
            internal_worker: true,
            in_container: false,
            container_role: None,
            update_index_url: None,
            tools: ToolOverrides::default(),
            updater_lock: tokio::sync::Mutex::new(()),
            restart_tx,
            ui_restart_notify: Arc::new(Notify::new()),
            ui_restart_count: Arc::new(AtomicU64::new(0)),
        })
    }

    pub fn request_restart(
        &self,
        reason: impl Into<String>,
        target_binary: Option<PathBuf>,
        target_web_dir: Option<PathBuf>,
    ) -> RestartRequest {
        let req = RestartRequest {
            reason: reason.into(),
            target_binary,
            target_web_dir,
            requested_at: chrono::Utc::now().to_rfc3339(),
        };
        let _ = self.restart_tx.send(Some(req.clone()));
        req
    }

    pub fn subscribe_restart(&self) -> watch::Receiver<Option<RestartRequest>> {
        self.restart_tx.subscribe()
    }

    pub fn trigger_ui_restart(&self) -> u64 {
        let count = self.ui_restart_count.fetch_add(1, Ordering::SeqCst) + 1;
        self.ui_restart_notify.notify_one();
        count
    }

    pub fn ui_restarts(&self) -> u64 {
        self.ui_restart_count.load(Ordering::SeqCst)
    }
}

/// Normalize a URL base path prefix (e.g. `"media/tools/"` -> `"/media/tools"`, `"/"` -> `""`).
pub fn normalize_base_path(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "/" {
        return Ok(String::new());
    }
    if trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains('\\')
        || !trimmed.bytes().all(|b| b.is_ascii_alphanumeric() || b"/-._~".contains(&b))
    {
        return Err(anyhow!(
            "Invalid base path '{raw}': use URL-safe letters, digits, hyphens, underscores, dots, tildes and slashes"
        ));
    }
    let segments: Vec<&str> = trimmed
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    if segments.is_empty() {
        return Ok(String::new());
    }
    if segments.iter().any(|s| *s == "." || *s == "..") {
        return Err(anyhow!(
            "Invalid base path '{raw}': path traversal segments are not allowed"
        ));
    }
    Ok(format!("/{}", segments.join("/")))
}

/// Parse an IP address string, accepting optional IPv6 brackets such as `[::]` or `[::1]`.
pub fn parse_bind_ip(host: &str) -> Result<IpAddr> {
    let trimmed = host.trim();
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    unbracketed
        .parse::<IpAddr>()
        .with_context(|| format!("Invalid bind host IP '{host}'"))
}

/// Bind a TCP listener with dual-stack IPv4/IPv6 support when `host` is `::` (or `[::]`).
pub async fn bind_tcp_listener(host: &str, port: u16) -> Result<tokio::net::TcpListener> {
    let ip = parse_bind_ip(host)?;
    if ip == IpAddr::V6(Ipv6Addr::UNSPECIFIED) {
        let socket = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))
            .context("creating IPv6 TCP socket")?;
        if let Err(err) = socket.set_only_v6(false) {
            warn!(%err, "OS refused dual-stack IPV6_V6ONLY=false; binding IPv6-only");
        }
        let _ = socket.set_reuse_address(true);
        let addr = SocketAddr::new(ip, port);
        socket
            .bind(&addr.into())
            .with_context(|| format!("binding dual-stack listener on {addr}"))?;
        socket.listen(1024).context("listening on dual-stack TCP socket")?;
        socket
            .set_nonblocking(true)
            .context("setting nonblocking on dual-stack socket")?;
        let std_listener: std::net::TcpListener = socket.into();
        return tokio::net::TcpListener::from_std(std_listener)
            .context("converting std TcpListener to tokio TcpListener");
    }

    let addr = SocketAddr::new(ip, port);
    tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("binding listener on {addr}"))
}

/// Build a local loopback URL suitable for opening in a browser or displaying to operators.
pub fn build_local_access_url(host: &str, port: u16, base_path: &str) -> String {
    let trimmed = host.trim();
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    let connect_host = match unbracketed {
        "0.0.0.0" | "" => "127.0.0.1".to_string(),
        "::" => "[::1]".to_string(),
        ip if ip.contains(':') => format!("[{ip}]"),
        other => other.to_string(),
    };
    if base_path.is_empty() {
        format!("http://{connect_host}:{port}/")
    } else {
        format!("http://{connect_host}:{port}{base_path}/")
    }
}

/// Open the console URL once on startup when `--open-browser` / `HELM_OPEN_BROWSER` is enabled.
/// Honors `HELM_BROWSER_CMD` as an explicit/testable opener hook.
pub fn launch_browser_once(url: &str) -> Result<bool> {
    if let Ok(custom) = std::env::var("HELM_BROWSER_CMD") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            let mut parts = trimmed.split_whitespace();
            if let Some(program) = parts.next() {
                let mut cmd = std::process::Command::new(program);
                for arg in parts {
                    cmd.arg(arg);
                }
                cmd.arg(url)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .with_context(|| format!("launching browser hook '{program}'"))?;
                return Ok(true);
            }
        }
    }

    #[cfg(target_os = "macos")]
    let spawn_res = std::process::Command::new("open").arg(url).spawn();
    #[cfg(target_os = "windows")]
    let spawn_res = std::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let spawn_res = std::process::Command::new("xdg-open").arg(url).spawn();

    spawn_res
        .map(|_| true)
        .with_context(|| format!("opening browser for {url}"))
}

/// Read the optional `version.json` file emitted alongside the built web bundle.
pub fn read_web_bundle_version(web_dir: Option<&Path>) -> Option<String> {
    let dir = web_dir?;
    let raw = std::fs::read_to_string(dir.join("version.json")).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    val.get("version")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Inject `<base href="..." />` and `window.__HELM_BASE_PATH__` into `index.html` when served
/// beneath a nested base path (or empty string at root).
pub fn inject_base_path_into_index_html(html: &str, base_path: &str) -> String {
    let base_href = if base_path.is_empty() {
        "/".to_string()
    } else {
        format!("{base_path}/")
    };
    let encoded_base = serde_json::to_string(base_path).unwrap_or_else(|_| "\"\"".to_string());
    let injection = format!(
        "<base href=\"{base_href}\" />\n    <script>window.__HELM_BASE_PATH__={encoded_base};</script>\n"
    );
    if let Some(pos) = html.find("<head>") {
        let insert_at = pos + "<head>".len();
        let mut out = String::with_capacity(html.len() + injection.len() + 8);
        out.push_str(&html[..insert_at]);
        out.push_str("\n    ");
        out.push_str(&injection);
        out.push_str(&html[insert_at..]);
        out
    } else {
        format!("{injection}{html}")
    }
}

pub async fn get_runtime_info(State(state): State<AppState>) -> ApiResult<Value> {
    let caps = state.workers.capabilities().await;
    let (slot, timezone) = helm_worker::current_schedule_slot_and_tz();
    let web_bundle_version = read_web_bundle_version(state.web_dir.as_deref());
    let version_mismatch = web_bundle_version
        .as_deref()
        .is_some_and(|w| w != state.version.as_str());
    let env_ca = std::env::var("HELM_CA_CERT")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let tls_policy = helm_worker::tls::evaluate_tls_policy(env_ca.as_deref());
    let rt = &state.runtime;

    Ok(Json(json!({
        "version": state.version,
        "webBundleVersion": web_bundle_version,
        "versionMismatch": version_mismatch,
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "pid": std::process::id(),
        "uptimeSecs": state.started_at.elapsed().as_secs(),
        "timezone": timezone,
        "scheduleSlot": slot,
        "host": rt.host,
        "port": rt.port,
        "uiPort": rt.ui_port,
        "uiRestartCount": rt.ui_restarts(),
        "basePath": rt.base_path,
        "internalWorker": rt.internal_worker,
        "inContainer": rt.in_container,
        "containerRole": rt.container_role,
        "paths": {
            "homeDir": rt.home_dir.to_string_lossy(),
            "configFile": rt.config_file.as_ref().map(|p| p.to_string_lossy().to_string()),
            "dataDir": rt.data_dir.to_string_lossy(),
            "dbPath": rt.data_dir.join("helm.db").to_string_lossy(),
            "logsDir": rt.logs_dir.to_string_lossy(),
            "cacheDir": rt.cache_dir.to_string_lossy(),
            "updatesDir": rt.updates_dir.to_string_lossy(),
            "webDir": state.web_dir.as_ref().map(|p| p.to_string_lossy().to_string()),
        },
        "tools": {
            "overrides": rt.tools,
            "resolvedPaths": caps.tool_paths,
            "versions": {
                "ffmpeg": caps.ffmpeg_version,
                "ffprobe": caps.ffprobe_version,
                "handbrake": caps.handbrake_version,
                "mkvpropedit": caps.mkvpropedit_version,
                "mkvmerge": caps.mkvmerge_version,
                "ccextractor": caps.ccextractor_version,
                "vmaf": caps.vmaf_version,
            }
        },
        "tlsPolicy": tls_policy,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_and_validates_base_path() {
        assert_eq!(normalize_base_path("").unwrap(), "");
        assert_eq!(normalize_base_path("/").unwrap(), "");
        assert_eq!(normalize_base_path("media/tools/").unwrap(), "/media/tools");
        assert_eq!(normalize_base_path("/media//tools/").unwrap(), "/media/tools");
        assert!(normalize_base_path("/media/../secret").is_err());
        assert!(normalize_base_path("/media?x=1").is_err());
        assert!(normalize_base_path("/media tools").is_err());
    }

    #[test]
    fn builds_local_access_urls_for_ipv4_ipv6_and_base_path() {
        assert_eq!(build_local_access_url("0.0.0.0", 8484, ""), "http://127.0.0.1:8484/");
        assert_eq!(build_local_access_url("::", 8485, "/media/tools"), "http://[::1]:8485/media/tools/");
        assert_eq!(build_local_access_url("::1", 8484, ""), "http://[::1]:8484/");
        assert_eq!(build_local_access_url("[::1]", 8484, "/app"), "http://[::1]:8484/app/");
    }

    #[test]
    fn injects_base_href_and_script_into_index_html() {
        let html = "<!doctype html><html><head><title>Helm</title></head><body></body></html>";
        let out = inject_base_path_into_index_html(html, "/media/tools");
        assert!(out.contains("<base href=\"/media/tools/\" />"));
        assert!(out.contains("window.__HELM_BASE_PATH__=\"/media/tools\""));
    }

    #[tokio::test]
    async fn dual_stack_listener_accepts_ipv4_and_ipv6_concurrently() {
        let Ok(listener) = bind_tcp_listener("::", 0).await else {
            // Host without IPv6 enabled
            return;
        };
        let port = listener.local_addr().unwrap().port();
        let accept_task = tokio::spawn(async move {
            let mut accepted = 0usize;
            for _ in 0..2 {
                if listener.accept().await.is_ok() {
                    accepted += 1;
                }
            }
            accepted
        });

        let c6 = tokio::net::TcpStream::connect(("::1", port)).await;
        let c4 = tokio::net::TcpStream::connect(("127.0.0.1", port)).await;
        assert!(c6.is_ok(), "IPv6 loopback client must connect to :: listener");
        // On dual-stack Linux hosts, IPv4 loopback also connects to [::] with IPV6_V6ONLY=false.
        if c4.is_ok() {
            let count = tokio::time::timeout(std::time::Duration::from_secs(2), accept_task)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(count, 2);
        } else {
            accept_task.abort();
        }
    }

    #[tokio::test]
    async fn base_path_dedicated_ui_port_and_server_only_mode_work_end_to_end() {
        use axum::body::Body;
        use axum::http::{Request, StatusCode};
        use tower::ServiceExt;

        let tmp = tempfile::tempdir().unwrap();
        let web_dir = tmp.path().join("web");
        std::fs::create_dir_all(web_dir.join("assets")).unwrap();
        std::fs::write(
            web_dir.join("index.html"),
            "<!doctype html><html><head><title>Helm</title></head><body>ok</body></html>",
        )
        .unwrap();
        std::fs::write(web_dir.join("assets/app.js"), "console.log('helm');").unwrap();
        std::fs::write(web_dir.join("version.json"), r#"{"version":"0.1.0"}"#).unwrap();

        let db = helm_db::Database::connect(&tmp.path().join("helm.db"))
            .await
            .unwrap();
        let (events_tx, _) = tokio::sync::broadcast::channel(16);
        // Server-only mode: internal_worker = false
        let workers = helm_worker::WorkerManager::new_with_options(
            db.clone(),
            events_tx.clone(),
            tmp.path().to_path_buf(),
            "0.1.0".into(),
            false,
        )
        .await
        .unwrap();
        assert!(!workers.internal_worker_enabled());
        let nodes = db.list_nodes().await.unwrap();
        assert!(
            nodes.iter().all(|n| n.status != "online"),
            "Server-only mode must not register an online embedded worker"
        );

        let wake = workers.clone();
        let watchers = crate::scanner::FolderWatchManager::new(
            db.clone(),
            events_tx.clone(),
            Arc::new(move || wake.notify_work()),
            workers.clone(),
        );
        let (restart_tx, _) = watch::channel(None);
        let runtime = Arc::new(RuntimeContext {
            host: "127.0.0.1".into(),
            port: 8484,
            ui_port: Some(8485),
            base_path: "/media/tools".into(),
            home_dir: tmp.path().to_path_buf(),
            config_file: None,
            data_dir: tmp.path().to_path_buf(),
            logs_dir: tmp.path().join("logs"),
            cache_dir: tmp.path().join("cache"),
            updates_dir: tmp.path().join("updates"),
            internal_worker: false,
            in_container: false,
            container_role: None,
            update_index_url: None,
            tools: ToolOverrides::default(),
            updater_lock: tokio::sync::Mutex::new(()),
            restart_tx,
            ui_restart_notify: Arc::new(Notify::new()),
            ui_restart_count: Arc::new(AtomicU64::new(0)),
        });
        let state = AppState {
            auth_runtime: Default::default(),
            db,
            workers,
            watchers,
            events: events_tx,
            data_dir: tmp.path().to_path_buf(),
            web_dir: Some(web_dir),
            started_at: std::time::Instant::now(),
            version: "0.1.0".into(),
            login_limiter: crate::auth::LoginRateLimiter::default(),
            backups: crate::BackupCoordinator::default(),
            oidc_states: crate::oidc::OidcStateStore::default(),
            runtime,
        };

        // Main server router: API + health under /media/tools, UI routes return 404 notice
        let api_app = crate::build_router(state.clone());
        let resp = api_app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/media/tools/api/v1/system/runtime")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let rt_json: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(rt_json["basePath"], "/media/tools");
        assert_eq!(rt_json["uiPort"], 8485);
        assert_eq!(rt_json["internalWorker"], false);

        let ui_on_api_port = api_app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/media/tools/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ui_on_api_port.status(), StatusCode::NOT_FOUND);

        // Dedicated UI router: serves index.html with injected base path + assets, rejects worker WS
        let ui_app = crate::build_ui_router(state);
        let idx = ui_app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/media/tools/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(idx.status(), StatusCode::OK);
        let idx_html = String::from_utf8(
            axum::body::to_bytes(idx.into_body(), 1024 * 1024)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(idx_html.contains("<base href=\"/media/tools/\" />"));
        assert!(idx_html.contains("window.__HELM_BASE_PATH__=\"/media/tools\""));

        let asset = ui_app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/media/tools/assets/app.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(asset.status(), StatusCode::OK);

        let ws_on_ui = ui_app
            .oneshot(
                Request::builder()
                    .uri("/media/tools/api/v1/nodes/ws")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ws_on_ui.status(), StatusCode::MISDIRECTED_REQUEST);
    }
}
