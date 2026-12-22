use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use axum::extract::State;
use axum::Json;
use chrono::{Local, Timelike, Utc};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::fs;
use tokio::io::AsyncWriteExt;
use tracing::info;

use crate::system_ops::{evaluate_node_version, parse_semver_triplet};
use crate::{ApiError, ApiResult, AppState};

const DEFAULT_UPDATE_INDEX_URL: &str = "https://api.github.com/repos/billerjo5/helm/releases";
const SETTINGS_KEY_STATE: &str = "updater_state";
const SETTINGS_KEY_POLICY: &str = "updater_policy";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleasePackage {
    pub os: String,
    pub arch: String,
    pub file_name: String,
    pub url: String,
    pub sha256: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default = "default_pkg_kind")]
    pub kind: String,
}

fn default_pkg_kind() -> String {
    "binary".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseEntry {
    pub version: String,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub packages: Vec<ReleasePackage>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ReleaseCatalog {
    pub latest: Option<String>,
    pub releases: Vec<ReleaseEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledReleaseRecord {
    pub version: String,
    pub binary_path: String,
    pub web_dir: Option<String>,
    pub sha256: Option<String>,
    pub installed_at: String,
    // Only stamped for an executable which has actually opened this schema.
    #[serde(default)]
    pub schema_fingerprint: Option<String>,
    #[serde(default)]
    pub executable_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RollbackPlan {
    pub keep_previous_versions: u32,
    pub health_check_timeout_secs: u64,
    pub auto_rollback_on_failure: bool,
}

impl Default for RollbackPlan {
    fn default() -> Self {
        Self {
            keep_previous_versions: 3,
            health_check_timeout_secs: 60,
            auto_rollback_on_failure: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AutoUpdatePolicy {
    pub enabled: bool,
    pub channel: String,
    pub window_start_hour: u8,
    pub window_end_hour: u8,
    pub auto_stage: bool,
    pub auto_relaunch: bool,
    pub align_nodes_after_drain: bool,
    pub rollback_plan: RollbackPlan,
}

impl Default for AutoUpdatePolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            channel: "stable".to_string(),
            window_start_hour: 3,
            window_end_hour: 5,
            auto_stage: true,
            auto_relaunch: false,
            align_nodes_after_drain: true,
            rollback_plan: RollbackPlan::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct UpdaterState {
    pub status: String,
    pub active_version: String,
    pub latest_available: Option<String>,
    pub staged_version: Option<String>,
    pub staged_binary_path: Option<String>,
    pub staged_web_dir: Option<String>,
    pub staged_sha256: Option<String>,
    pub previous_version: Option<String>,
    pub previous_binary_path: Option<String>,
    pub history: Vec<InstalledReleaseRecord>,
    pub cached_releases: Vec<ReleaseEntry>,
    pub last_checked_at: Option<String>,
    pub last_updated_at: Option<String>,
    pub last_error: Option<String>,
    pub drain_paused_node_ids: Vec<String>,
}

impl Default for UpdaterState {
    fn default() -> Self {
        Self {
            status: "idle".to_string(),
            active_version: env!("CARGO_PKG_VERSION").to_string(),
            latest_available: None,
            staged_version: None,
            staged_binary_path: None,
            staged_web_dir: None,
            staged_sha256: None,
            previous_version: None,
            previous_binary_path: None,
            history: Vec::new(),
            cached_releases: Vec::new(),
            last_checked_at: None,
            last_updated_at: None,
            last_error: None,
            drain_paused_node_ids: Vec::new(),
        }
    }
}

fn validate_version_token(raw: &str) -> Result<String> {
    let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err(anyhow!("Version must be between 1 and 64 characters"));
    }
    if trimmed == "." || trimmed.contains("..")
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
    {
        return Err(anyhow!(
            "Invalid version string '{raw}': only alphanumerics, '.', '-', '_', '+' are permitted"
        ));
    }
    Ok(trimmed.to_string())
}

fn resolve_index_url(state: &AppState) -> String {
    if let Some(ref url) = state.runtime.update_index_url {
        let trimmed = url.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Ok(env_url) = std::env::var("HELM_UPDATE_INDEX_URL") {
        let trimmed = env_url.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    DEFAULT_UPDATE_INDEX_URL.to_string()
}

fn parse_catalog_value(val: Value) -> Result<ReleaseCatalog> {
    if val.is_object() && val.get("releases").is_some() {
        let mut catalog: ReleaseCatalog =
            serde_json::from_value(val).context("Parsing Helm release manifest JSON")?;
        if catalog.latest.is_none() {
            catalog.latest = catalog
                .releases
                .iter()
                .find(|r| !r.prerelease)
                .or_else(|| catalog.releases.first())
                .map(|r| r.version.clone());
        }
        return Ok(catalog);
    }

    // Parse GitHub Releases API array cleanly
    if let Some(arr) = val.as_array() {
        let mut releases = Vec::new();
        for item in arr {
            let tag = item
                .get("tag_name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if tag.is_empty() {
                continue;
            }
            let version = tag.strip_prefix('v').unwrap_or(tag).to_string();
            let published_at = item
                .get("published_at")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let prerelease = item
                .get("prerelease")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let notes = item
                .get("body")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let mut packages = Vec::new();
            if let Some(assets) = item.get("assets").and_then(|v| v.as_array()) {
                for asset in assets {
                    let name = asset
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let url = asset
                        .get("browser_download_url")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    if name.is_empty() || url.is_empty() || name.ends_with(".sha256") || name == "SHA256SUMS" {
                        continue;
                    }
                    let lower = name.to_ascii_lowercase();
                    let os = if lower.contains("linux") {
                        "linux"
                    } else if lower.contains("windows") || lower.ends_with(".zip") {
                        "windows"
                    } else if lower.contains("darwin") || lower.contains("macos") {
                        "macos"
                    } else {
                        continue;
                    };
                    let arch = if lower.contains("arm64") || lower.contains("aarch64") {
                        "aarch64"
                    } else if lower.contains("x86_64") || lower.contains("amd64") || lower.contains("x64") {
                        "x86_64"
                    } else {
                        continue;
                    };
                    let kind = if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
                        "tar.gz"
                    } else if lower.ends_with(".zip") {
                        "zip"
                    } else {
                        "binary"
                    };
                    let sha256 = asset
                        .get("digest")
                        .and_then(|v| v.as_str())
                        .and_then(|d| d.strip_prefix("sha256:"))
                        .unwrap_or("")
                        .to_string();
                    let size_bytes = asset
                        .get("size")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    packages.push(ReleasePackage {
                        os: os.to_string(),
                        arch: arch.to_string(),
                        file_name: name.to_string(),
                        url: url.to_string(),
                        sha256,
                        size_bytes,
                        kind: kind.to_string(),
                    });
                }
            }
            releases.push(ReleaseEntry {
                version,
                published_at,
                prerelease,
                notes,
                packages,
            });
        }
        let latest = releases
            .iter()
            .find(|r| !r.prerelease)
            .or_else(|| releases.first())
            .map(|r| r.version.clone());
        return Ok(ReleaseCatalog { latest, releases });
    }

    Err(anyhow!("Unsupported release index JSON format"))
}

fn resolve_ca_cert_from_env() -> Option<PathBuf> {
    std::env::var("HELM_CA_CERT")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

async fn fetch_release_catalog(state: &AppState) -> Result<ReleaseCatalog> {
    let url = resolve_index_url(state);
    let ca_cert = resolve_ca_cert_from_env();
    let client = helm_worker::tls::build_http_client(
        ca_cert.as_deref(),
        Some(Duration::from_secs(20)),
        Some(Duration::from_secs(10)),
        false,
    )?;
    let resp = client
        .get(&url)
        .header("User-Agent", format!("helm/{}", state.version))
        .header("Accept", "application/json")
        .send()
        .await
        .with_context(|| format!("Fetching release catalog from {url}"))?;
    if !resp.status().is_success() {
        return Err(anyhow!(
            "Release catalog request to {url} returned HTTP {}",
            resp.status()
        ));
    }
    let val: Value = resp
        .json()
        .await
        .context("Decoding release catalog JSON")?;
    parse_catalog_value(val)
}

async fn load_updater_state(state: &AppState) -> UpdaterState {
    let mut st = state
        .db
        .get_setting(SETTINGS_KEY_STATE)
        .await
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_value::<UpdaterState>(v).ok())
        .unwrap_or_default();
    st.active_version = state.version.clone();
    st
}

async fn save_updater_state(state: &AppState, st: &UpdaterState) -> Result<()> {
    state
        .db
        .set_setting(SETTINGS_KEY_STATE, &serde_json::to_value(st)?)
        .await
}

async fn load_updater_policy(state: &AppState) -> AutoUpdatePolicy {
    state
        .db
        .get_setting(SETTINGS_KEY_POLICY)
        .await
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_value::<AutoUpdatePolicy>(v).ok())
        .unwrap_or_default()
}

/// Reconcile transient updater states (`relaunching` / `draining`) after a server restart or
/// crash so a newly launched release cleanly transitions back to `idle` (or `staged`).
pub async fn reconcile_state_on_startup(state: &AppState) {
    let mut st = load_updater_state(state).await;
    let mut changed = false;

    if !st.drain_paused_node_ids.is_empty() {
        state
            .workers
            .restore_paused_nodes(&st.drain_paused_node_ids)
            .await;
        st.drain_paused_node_ids.clear();
        changed = true;
    }

    if matches!(st.status.as_str(), "relaunching" | "draining") {
        if st.staged_version.as_deref() == Some(state.version.as_str()) {
            st.staged_version = None;
            st.staged_binary_path = None;
            st.staged_web_dir = None;
            st.staged_sha256 = None;
            st.status = "idle".to_string();
        } else if st
            .staged_binary_path
            .as_deref()
            .is_some_and(|p| Path::new(p).is_file())
        {
            st.status = "staged".to_string();
        } else {
            st.staged_version = None;
            st.staged_binary_path = None;
            st.staged_web_dir = None;
            st.staged_sha256 = None;
            st.status = "idle".to_string();
        }
        st.last_updated_at = Some(Utc::now().to_rfc3339());
        changed = true;
    }

    if changed {
        let _ = save_updater_state(state, &st).await;
    }
}

fn is_newer_version(candidate: &str, current: &str) -> bool {
    match (parse_semver_triplet(candidate), parse_semver_triplet(current)) {
        (Some(c), Some(cur)) => c > cur,
        _ => candidate.trim() != current.trim(),
    }
}

fn is_older_version(candidate: &str, current: &str) -> bool {
    match (parse_semver_triplet(candidate), parse_semver_triplet(current)) {
        (Some(c), Some(cur)) => c < cur,
        _ => false,
    }
}

fn normalize_arch(raw: &str) -> &str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "amd64" | "x64" | "x86_64" => "x86_64",
        "arm64" | "aarch64" => "aarch64",
        other => {
            if other == "x86_64" {
                "x86_64"
            } else {
                raw.trim()
            }
        }
    }
}

fn matches_platform(pkg: &ReleasePackage, os: &str, arch: &str) -> bool {
    pkg.os.eq_ignore_ascii_case(os.trim())
        && normalize_arch(&pkg.arch).eq_ignore_ascii_case(normalize_arch(arch))
}

async fn executable_digest(path: PathBuf) -> Result<String> {
    tokio::task::spawn_blocking(move || -> Result<String> {
        let mut file = std::fs::File::open(path)?;
        let mut digest = Sha256::new();
        std::io::copy(&mut file, &mut digest)?;
        Ok(hex::encode(digest.finalize()))
    }).await?
}

async fn record_running_release(state: &AppState, st: &mut UpdaterState) -> Option<String> {
    let path = std::env::current_exe().ok()?;
    if !path.is_file() {
        return None;
    }
    let binary_path = path.to_str()?.to_owned();
    let digest = executable_digest(path).await.ok()?;
    let package_hash = st.history.iter()
        .find(|h| h.version == state.version && h.binary_path == binary_path)
        .and_then(|h| h.sha256.clone());
    st.history.retain(|h| h.version != state.version);
    st.history.push(InstalledReleaseRecord {
        version: state.version.clone(),
        binary_path: binary_path.clone(),
        web_dir: state.web_dir.as_ref().map(|p| p.to_string_lossy().into_owned()),
        sha256: package_hash,
        installed_at: Utc::now().to_rfc3339(),
        schema_fingerprint: Some(helm_db::Database::schema_fingerprint()),
        executable_sha256: Some(digest),
    });
    Some(binary_path)
}

fn compatible_executable<'a>(st: &'a UpdaterState, version: &str, path: &Path) -> Option<&'a str> {
    let schema = helm_db::Database::schema_fingerprint();
    st.history.iter().rev().find(|h| {
        h.version == version && Path::new(&h.binary_path) == path
            && h.schema_fingerprint.as_ref() == Some(&schema) && path.is_file()
    })?.executable_sha256.as_deref()
}

fn rollback_available(st: &UpdaterState) -> bool {
    rollback_target(st, None).is_some_and(|(v, p)| compatible_executable(st, &v, &p).is_some())
}

fn rollback_target(st: &UpdaterState, requested: Option<&str>) -> Option<(String, PathBuf)> {
    if let Some(ver) = requested {
        return st.history.iter().rev().find(|h| h.version == ver)
            .map(|h| (h.version.clone(), PathBuf::from(&h.binary_path)));
    }
    if let (Some(ver), Some(path)) = (&st.previous_version, &st.previous_binary_path) {
        return Some((ver.clone(), PathBuf::from(path)));
    }
    st.history
        .iter()
        .rev()
        .find(|h| h.version != st.active_version)
        .map(|h| (h.version.clone(), PathBuf::from(&h.binary_path)))
}

// ─── HTTP Handlers ───────────────────────────────────────────────────────────

pub async fn get_updater_status(State(state): State<AppState>) -> ApiResult<Value> {
    let st = load_updater_state(&state).await;
    let policy = load_updater_policy(&state).await;
    let nodes = state.db.list_nodes().await.unwrap_or_default();
    let node_alignments: Vec<Value> = nodes
        .iter()
        .map(|n| {
            let compat = evaluate_node_version(&state.version, &n.version);
            json!({
                "nodeId": n.id,
                "name": n.name,
                "isEmbedded": n.is_embedded,
                "status": n.status,
                "version": n.version,
                "os": n.os,
                "arch": n.arch,
                "compatible": compat.compatible,
                "alignmentStatus": compat.status,
                "reason": compat.reason,
            })
        })
        .collect();
    let rollback_available = rollback_available(&st);
    let update_available = st
        .latest_available
        .as_deref()
        .is_some_and(|latest| is_newer_version(latest, &state.version));
    let web_bundle_version = crate::runtime::read_web_bundle_version(state.web_dir.as_deref());

    Ok(Json(json!({
        "state": st,
        "policy": policy,
        "serverVersion": state.version,
        "webBundleVersion": web_bundle_version,
        "versionMismatch": web_bundle_version.as_deref().is_some_and(|w| w != state.version.as_str()),
        "inContainer": state.runtime.in_container,
        "indexUrl": resolve_index_url(&state),
        "updatesDir": state.runtime.updates_dir.to_string_lossy(),
        "updateAvailable": update_available,
        "rollbackAvailable": rollback_available,
        "nodeAlignments": node_alignments,
    })))
}

pub async fn put_updater_policy(
    State(state): State<AppState>,
    Json(policy): Json<AutoUpdatePolicy>,
) -> ApiResult<AutoUpdatePolicy> {
    if policy.window_start_hour > 23 || policy.window_end_hour > 23 {
        return Err(ApiError::bad_request(
            "windowStartHour and windowEndHour must be between 0 and 23",
        ));
    }
    if !matches!(policy.channel.as_str(), "stable" | "prerelease") {
        return Err(ApiError::bad_request(
            "channel must be 'stable' or 'prerelease'",
        ));
    }
    if policy.rollback_plan.keep_previous_versions == 0
        || policy.rollback_plan.keep_previous_versions > 20
    {
        return Err(ApiError::bad_request(
            "rollbackPlan.keepPreviousVersions must be between 1 and 20",
        ));
    }
    let policy_val = serde_json::to_value(&policy).map_err(anyhow::Error::from)?;
    state
        .db
        .set_setting(SETTINGS_KEY_POLICY, &policy_val)
        .await?;
    Ok(Json(policy))
}

pub async fn check_updates(State(state): State<AppState>) -> ApiResult<Value> {
    let _operation = state.runtime.updater_lock.try_lock().map_err(|_| {
        ApiError::conflict("Another updater operation is in progress")
    })?;
    let mut st = load_updater_state(&state).await;
    st.status = "checking".to_string();
    st.last_error = None;
    save_updater_state(&state, &st).await?;

    let catalog = match fetch_release_catalog(&state).await {
        Ok(c) => c,
        Err(err) => {
            st.status = "failed".to_string();
            st.last_error = Some(err.to_string());
            let _ = save_updater_state(&state, &st).await;
            return Err(ApiError::bad_request(err.to_string()));
        }
    };

    st.latest_available = catalog.latest.clone();
    st.cached_releases = catalog.releases.clone();
    st.last_checked_at = Some(Utc::now().to_rfc3339());
    st.status = if st
        .staged_binary_path
        .as_deref()
        .is_some_and(|p| Path::new(p).is_file())
    {
        "staged".to_string()
    } else {
        "idle".to_string()
    };
    save_updater_state(&state, &st).await?;

    let update_available = catalog
        .latest
        .as_deref()
        .is_some_and(|latest| is_newer_version(latest, &state.version));

    Ok(Json(json!({
        "currentVersion": state.version,
        "latestVersion": catalog.latest,
        "updateAvailable": update_available,
        "checkedAt": st.last_checked_at,
        "inContainer": state.runtime.in_container,
        "releases": catalog.releases.iter().map(|r| json!({
            "version": r.version,
            "publishedAt": r.published_at,
            "prerelease": r.prerelease,
            "notes": r.notes,
            "packagesCount": r.packages.len(),
        })).collect::<Vec<_>>(),
    })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PackagesRequest {
    pub version: Option<String>,
    pub os: Option<String>,
    pub arch: Option<String>,
}

pub async fn list_update_packages(
    State(state): State<AppState>,
    payload: Option<Json<PackagesRequest>>,
) -> ApiResult<Value> {
    let req = payload.map(|p| p.0).unwrap_or_default();
    let catalog = fetch_release_catalog(&state)
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?;

    let target_os = req
        .os
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(std::env::consts::OS);
    let target_arch = req
        .arch
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(std::env::consts::ARCH);

    let chosen_release = if let Some(ref ver) = req.version {
        let clean = validate_version_token(ver).map_err(|e| ApiError::bad_request(e.to_string()))?;
        catalog
            .releases
            .iter()
            .find(|r| r.version == clean)
            .ok_or_else(|| ApiError::not_found(format!("Release version '{clean}' not found")))?
    } else if let Some(ref latest) = catalog.latest {
        catalog
            .releases
            .iter()
            .find(|r| r.version == *latest)
            .or_else(|| catalog.releases.first())
            .ok_or_else(|| ApiError::not_found("No releases available in catalog"))?
    } else {
        catalog
            .releases
            .first()
            .ok_or_else(|| ApiError::not_found("No releases available in catalog"))?
    };

    let matching: Vec<&ReleasePackage> = chosen_release
        .packages
        .iter()
        .filter(|p| matches_platform(p, target_os, target_arch))
        .collect();

    Ok(Json(json!({
        "version": chosen_release.version,
        "publishedAt": chosen_release.published_at,
        "notes": chosen_release.notes,
        "os": target_os,
        "arch": normalize_arch(target_arch),
        "packages": matching,
        "allPackages": chosen_release.packages,
    })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallUpdateRequest {
    pub version: String,
    pub os: Option<String>,
    pub arch: Option<String>,
    pub allow_downgrade: Option<bool>,
}

async fn download_and_verify_package(
    pkg: &ReleasePackage,
    dest_part: &Path,
    user_agent: &str,
) -> Result<(u64, String)> {
    let expected = pkg.sha256.trim().to_ascii_lowercase();
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(anyhow!(
            "Release package '{}' is missing a valid 64-character SHA-256 checksum",
            pkg.file_name
        ));
    }

    let ca_cert = resolve_ca_cert_from_env();
    let client = helm_worker::tls::build_http_client(
        ca_cert.as_deref(),
        Some(Duration::from_secs(300)),
        Some(Duration::from_secs(15)),
        false,
    )?;
    let resp = client
        .get(&pkg.url)
        .header("User-Agent", user_agent)
        .send()
        .await
        .with_context(|| format!("Downloading release package from {}", pkg.url))?;
    if !resp.status().is_success() {
        return Err(anyhow!(
            "Package download {} failed with HTTP {}",
            pkg.url,
            resp.status()
        ));
    }

    if let Some(parent) = dest_part.parent() {
        fs::create_dir_all(parent).await?;
    }
    let mut file = fs::File::create(dest_part).await?;
    let mut hasher = Sha256::new();
    let mut total_bytes: u64 = 0;
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let bytes = chunk.context("Reading release package stream")?;
        total_bytes += bytes.len() as u64;
        if pkg.size_bytes != 0 && total_bytes > pkg.size_bytes {
            return Err(anyhow!("Release package exceeds its advertised size"));
        }
        hasher.update(&bytes);
        file.write_all(&bytes).await?;
    }
    file.flush().await?;
    drop(file);

    if pkg.size_bytes != 0 && total_bytes != pkg.size_bytes {
        return Err(anyhow!("Release package size does not match the catalog"));
    }
    let actual = hex::encode(hasher.finalize());
    if actual != expected {
        let _ = fs::remove_file(dest_part).await;
        return Err(anyhow!(
            "SHA-256 verification failed for '{}': expected {}, got {}",
            pkg.file_name,
            expected,
            actual
        ));
    }

    Ok((total_bytes, actual))
}

async fn stage_downloaded_package(
    pkg: &ReleasePackage,
    downloaded_file: &Path,
    stage_dir: &Path,
) -> Result<(PathBuf, Option<PathBuf>)> {
    fs::create_dir(stage_dir).await?;

    let bin_name = if cfg!(windows) { "helm.exe" } else { "helm" };
    let target_bin = stage_dir.join(bin_name);

    match pkg.kind.to_ascii_lowercase().as_str() {
        "binary" => {
            fs::rename(downloaded_file, &target_bin).await?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&target_bin, std::fs::Permissions::from_mode(0o755)).await?;
            }
            Ok((target_bin, None))
        }
        "tar.gz" | "tgz" => {
            // Inspect archive listing first to reject absolute paths or `..` traversal
            let list_out = tokio::process::Command::new("tar")
                .args(["-tzf"])
                .arg(downloaded_file)
                .output()
                .await
                .context("Inspecting tar.gz release archive")?;
            if !list_out.status.success() {
                return Err(anyhow!("Failed to list tar.gz archive contents"));
            }
            for line in String::from_utf8_lossy(&list_out.stdout).lines() {
                let entry = line.trim();
                if entry.starts_with('/')
                    || entry.contains("..")
                    || entry.contains('\\')
                {
                    return Err(anyhow!(
                        "Unsafe entry '{entry}' rejected inside release archive"
                    ));
                }
            }
            let types = tokio::process::Command::new("tar")
                .arg("-tvzf")
                .arg(downloaded_file)
                .output()
                .await
                .context("Inspecting release archive entry types")?;
            if !types.status.success()
                || !types.stdout.split(|byte| *byte == b'\n')
                    .filter(|line| !line.is_empty())
                    .all(|line| matches!(line.first(), Some(b'-' | b'd')))
            {
                return Err(anyhow!("Release archives may contain only regular files and directories"));
            }
            let extract_out = tokio::process::Command::new("tar")
                .args(["-xzf"])
                .arg(downloaded_file)
                .arg("-C")
                .arg(stage_dir)
                .output()
                .await
                .context("Extracting tar.gz release archive")?;
            let _ = fs::remove_file(downloaded_file).await;
            if !extract_out.status.success() {
                return Err(anyhow!(
                    "Failed to extract release archive: {}",
                    String::from_utf8_lossy(&extract_out.stderr).trim()
                ));
            }
            if !target_bin.is_file() {
                return Err(anyhow!(
                    "Extracted release archive did not contain '{bin_name}'"
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&target_bin, std::fs::Permissions::from_mode(0o755)).await?;
            }
            let web_dir = stage_dir.join("web");
            let staged_web = if web_dir.join("index.html").is_file() {
                Some(web_dir)
            } else {
                None
            };
            Ok((target_bin, staged_web))
        }
        other => Err(anyhow!("Unsupported release package kind '{other}'")),
    }
}

pub async fn install_update(
    State(state): State<AppState>,
    Json(req): Json<InstallUpdateRequest>,
) -> ApiResult<Value> {
    let _operation = state.runtime.updater_lock.try_lock().map_err(|_| {
        ApiError::conflict("Another updater operation is in progress")
    })?;
    install_release(state.clone(), req, None).await
}

async fn install_release(
    state: AppState,
    req: InstallUpdateRequest,
    catalog: Option<ReleaseCatalog>,
) -> ApiResult<Value> {
    if state.runtime.in_container {
        return Err(ApiError::conflict(
            "Native binary updates are disabled inside containers (HELM_IN_CONTAINER=true). Update the pinned container image tag instead.",
        ));
    }

    let target_version =
        validate_version_token(&req.version).map_err(|e| ApiError::bad_request(e.to_string()))?;
    let is_downgrade = is_older_version(&target_version, &state.version);
    if is_downgrade && req.allow_downgrade == Some(false) {
        return Err(ApiError::bad_request(format!(
            "Target version {target_version} is older than active version {} and allowDowngrade is false",
            state.version
        )));
    }

    let mut st = load_updater_state(&state).await;
    st.status = "downloading".to_string();
    st.last_error = None;
    save_updater_state(&state, &st).await?;

    let catalog = match match catalog {
        Some(catalog) => Ok(catalog),
        None => fetch_release_catalog(&state).await,
    } {
        Ok(c) => c,
        Err(err) => {
            st.status = "failed".to_string();
            st.last_error = Some(err.to_string());
            let _ = save_updater_state(&state, &st).await;
            return Err(ApiError::bad_request(err.to_string()));
        }
    };

    let release = match catalog.releases.iter().find(|r| r.version == target_version) {
        Some(r) => r,
        None => {
            st.status = "failed".to_string();
            let msg = format!("Release version '{target_version}' not found in catalog");
            st.last_error = Some(msg.clone());
            let _ = save_updater_state(&state, &st).await;
            return Err(ApiError::not_found(msg));
        }
    };

    let target_os = req
        .os
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(std::env::consts::OS);
    let target_arch = req
        .arch
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(std::env::consts::ARCH);

    let pkg = match release
        .packages
        .iter()
        .find(|p| matches_platform(p, target_os, target_arch))
    {
        Some(p) => p,
        None => {
            st.status = "failed".to_string();
            let msg = format!(
                "No release package for {target_os}/{target_arch} in version {target_version}"
            );
            st.last_error = Some(msg.clone());
            let _ = save_updater_state(&state, &st).await;
            return Err(ApiError::not_found(msg));
        }
    };

    let downloads_dir = state.runtime.updates_dir.join("downloads");
    let generation = uuid::Uuid::new_v4().simple();
    let part_file = downloads_dir.join(format!("{generation}.part"));
    let ua = format!("helm/{}", state.version);
    let (bytes_downloaded, verified_sha256) =
        match download_and_verify_package(pkg, &part_file, &ua).await {
            Ok(res) => res,
            Err(err) => {
                let _ = fs::remove_file(&part_file).await;
                st.status = "failed".to_string();
                st.last_error = Some(err.to_string());
                let _ = save_updater_state(&state, &st).await;
                return Err(ApiError::bad_request(err.to_string()));
            }
        };

    let stage_dir = state.runtime.updates_dir.join(format!("{target_version}-{generation}"));
    let (staged_bin, staged_web) = match stage_downloaded_package(pkg, &part_file, &stage_dir).await {
        Ok(res) => res,
        Err(err) => {
            let _ = fs::remove_file(&part_file).await;
            let _ = fs::remove_dir_all(&stage_dir).await;
            st.status = "failed".to_string();
            st.last_error = Some(err.to_string());
            let _ = save_updater_state(&state, &st).await;
            return Err(ApiError::bad_request(err.to_string()));
        }
    };

    if state.version != target_version {
        st.previous_binary_path = record_running_release(&state, &mut st).await;
        st.previous_version = st.previous_binary_path.as_ref().map(|_| state.version.clone());
    }

    let now_iso = Utc::now().to_rfc3339();
    st.history.retain(|h| h.version != target_version);
    st.history.push(InstalledReleaseRecord {
        version: target_version.clone(),
        binary_path: staged_bin.to_string_lossy().to_string(),
        web_dir: staged_web.as_ref().map(|p| p.to_string_lossy().to_string()),
        sha256: Some(verified_sha256.clone()),
        installed_at: now_iso.clone(),
        schema_fingerprint: None,
        executable_sha256: None,
    });
    let policy = load_updater_policy(&state).await;
    let max_history = (policy.rollback_plan.keep_previous_versions as usize)
        .saturating_add(2)
        .max(2);
    if st.history.len() > max_history {
        let excess = st.history.len() - max_history;
        st.history.drain(0..excess);
    }

    st.status = "staged".to_string();
    st.latest_available = catalog.latest;
    st.cached_releases = catalog.releases;
    st.staged_version = Some(target_version.clone());
    st.staged_binary_path = Some(staged_bin.to_string_lossy().to_string());
    st.staged_web_dir = staged_web.as_ref().map(|p| p.to_string_lossy().to_string());
    st.staged_sha256 = Some(verified_sha256.clone());
    st.last_updated_at = Some(now_iso.clone());
    st.last_error = None;
    save_updater_state(&state, &st).await?;

    let meta_path = state.runtime.updates_dir.join("staged-release.json");
    if let Ok(meta_json) = serde_json::to_string_pretty(&json!({
        "version": target_version,
        "binaryPath": staged_bin.to_string_lossy(),
        "webDir": staged_web.as_ref().map(|p| p.to_string_lossy().to_string()),
        "sha256": verified_sha256,
        "previousVersion": st.previous_version,
        "previousBinaryPath": st.previous_binary_path,
        "stagedAt": now_iso,
    })) {
        let _ = fs::write(&meta_path, meta_json).await;
    }

    info!(
        version = %target_version,
        sha256 = %verified_sha256,
        bytes = bytes_downloaded,
        binary = %staged_bin.display(),
        "Staged verified Helm release"
    );

    Ok(Json(json!({
        "ok": true,
        "staged": true,
        "version": target_version,
        "isDowngrade": is_downgrade,
        "sha256Verified": true,
        "sha256": verified_sha256,
        "bytesDownloaded": bytes_downloaded,
        "binaryPath": staged_bin.to_string_lossy(),
        "webDir": staged_web.as_ref().map(|p| p.to_string_lossy().to_string()),
        "previousVersion": st.previous_version,
        "rollbackAvailable": rollback_available(&st),
    })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RelaunchRequest {
    pub version: Option<String>,
    pub rollback: Option<bool>,
    pub drain_nodes: Option<bool>,
    pub drain_timeout_secs: Option<u64>,
    pub align_nodes: Option<bool>,
    pub force: Option<bool>,
    pub dry_run: Option<bool>,
}

pub async fn relaunch_update(
    State(state): State<AppState>,
    payload: Option<Json<RelaunchRequest>>,
) -> ApiResult<Value> {
    let _operation = state.runtime.updater_lock.try_lock().map_err(|_| {
        ApiError::conflict("Another updater operation is in progress")
    })?;
    relaunch_release(state.clone(), payload.map(|p| p.0).unwrap_or_default()).await
}

async fn relaunch_release(state: AppState, req: RelaunchRequest) -> ApiResult<Value> {
    let dry_run = req.dry_run.unwrap_or(false)
        || std::env::var("HELM_UPDATER_NO_EXEC")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true"));
    if !dry_run && std::env::var("HELM_RESTART_MODE").is_ok_and(|mode| mode.eq_ignore_ascii_case("exit")) {
        return Err(ApiError::conflict("This supervisor restarts the configured executable. Deploy the staged release through the supervisor."));
    }
    if state.runtime.in_container && !dry_run {
        return Err(ApiError::conflict(
            "Native binary relaunch is disabled inside containers (HELM_IN_CONTAINER=true). Recreate the container with the target image tag instead.",
        ));
    }

    let mut st = load_updater_state(&state).await;
    let is_rollback = req.rollback.unwrap_or(false);

    let (target_version, target_binary) = if is_rollback {
        let requested_ver = req
            .version
            .as_deref()
            .map(validate_version_token)
            .transpose()
            .map_err(|e| ApiError::bad_request(e.to_string()))?;
        rollback_target(&st, requested_ver.as_deref()).ok_or_else(|| {
            ApiError::conflict("No previous release binary is available for rollback")
        })?
    } else if let Some(ref ver_raw) = req.version {
        let ver = validate_version_token(ver_raw).map_err(|e| ApiError::bad_request(e.to_string()))?;
        if st.staged_version.as_deref() == Some(ver.as_str()) {
            let p = st
                .staged_binary_path
                .as_ref()
                .map(PathBuf::from)
                .ok_or_else(|| ApiError::conflict("Staged release path missing"))?;
            (ver, p)
        } else if let Some(rec) = st.history.iter().rev().find(|h| h.version == ver) {
            (rec.version.clone(), PathBuf::from(&rec.binary_path))
        } else {
            return Err(ApiError::conflict(format!(
                "Version '{ver}' is not staged yet. Run updater install first."
            )));
        }
    } else {
        let ver = st.staged_version.clone().ok_or_else(|| {
            ApiError::conflict("No staged update available. Run updater install first.")
        })?;
        let bin = st
            .staged_binary_path
            .clone()
            .map(PathBuf::from)
            .ok_or_else(|| ApiError::conflict("Staged release binary path missing"))?;
        (ver, bin)
    };

    if !target_binary.is_file() {
        return Err(ApiError::conflict(format!(
            "Target release binary '{}' does not exist on disk",
            target_binary.display()
        )));
    }

    // Relaunch by explicit version and staged downgrades must obey the same
    // guard as the rollback button, before draining workers or changing pointers.
    let staged = st.staged_version.as_ref() == Some(&target_version)
        && st.staged_binary_path.as_deref().map(Path::new) == Some(target_binary.as_path());
    if is_rollback || !staged || is_older_version(&target_version, &state.version) {
        let expected = compatible_executable(&st, &target_version, &target_binary)
            .ok_or_else(|| ApiError::conflict(
                "Rollback database compatibility is unknown or migrations differ. Restore a matching backup offline."
            ))?;
        if executable_digest(target_binary.clone()).await.ok().as_deref() != Some(expected) {
            return Err(ApiError::conflict("Rollback executable changed or cannot be read"));
        }
    }

    if dry_run {
        return Ok(Json(json!({
            "ok": true,
            "relaunching": false,
            "dryRun": true,
            "rollback": is_rollback,
            "fromVersion": state.version,
            "targetVersion": target_version,
            "targetBinary": target_binary.to_string_lossy(),
            "drainedActiveJobs": false,
            "alignedRemoteNodes": [],
            "terminatedHelpers": 0,
        })));
    }

    // Drain active workers before switching versions
    let drain_nodes = req.drain_nodes.unwrap_or(true);
    let force = req.force.unwrap_or(false);
    let drain_timeout = Duration::from_secs(req.drain_timeout_secs.unwrap_or(30).clamp(1, 3600));
    let mut drained_jobs_waited = false;
    let drain = if drain_nodes {
        let drain = state.workers.begin_dispatch_drain().await
            .map_err(|err| ApiError::conflict(err.to_string()))?;
        let started = Instant::now();
        while state.workers.active_job_count().await > 0 {
            drained_jobs_waited = true;
            if started.elapsed() >= drain_timeout {
                if !force {
                    let active = state.workers.active_job_ids().await;
                    st.last_error = Some(format!(
                        "Drain timed out after {}s with {} active job(s)",
                        drain_timeout.as_secs(),
                        active.len()
                    ));
                    save_updater_state(&state, &st).await?;
                    return Err(ApiError::conflict(format!(
                        "Timed out waiting for {} active worker job(s) to drain before relaunch; retry once idle or pass force=true",
                        active.len()
                    )));
                }
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Some(drain)
    } else {
        None
    };

    // Restart control-capable idle remote nodes. Their supervisor owns binary deployment.
    let mut aligned_remote_nodes = Vec::new();
    if req.align_nodes.unwrap_or(true) {
        if let Ok(nodes) = state.db.list_nodes().await {
            for node in nodes {
                if !node.is_embedded && node.status == "online" && node.version != target_version {
                    if state.workers.request_agent_stop(&node.id, true).await.is_ok() {
                        aligned_remote_nodes.push(node.id);
                    }
                }
            }
        }
    }

    // Update active-release pointer & Unix `current` symlink atomically
    let prior_version = state.version.clone();
    let prior_binary = if prior_version != target_version {
        record_running_release(&state, &mut st).await
    } else {
        st.previous_binary_path.clone()
    };
    let target_web_dir = st
        .history
        .iter()
        .rev()
        .find(|h| h.version == target_version)
        .and_then(|h| h.web_dir.clone())
        .or_else(|| {
            if st.staged_version.as_deref() == Some(target_version.as_str()) {
                st.staged_web_dir.clone()
            } else {
                None
            }
        })
        .map(PathBuf::from)
        .filter(|p| p.join("index.html").is_file());

    let active_pointer_path = state.runtime.updates_dir.join("active-release.json");
    let now_iso = Utc::now().to_rfc3339();
    if let Ok(ptr_json) = serde_json::to_string_pretty(&json!({
        "version": target_version,
        "binaryPath": target_binary.to_string_lossy(),
        "webDir": target_web_dir.as_ref().map(|p| p.to_string_lossy().to_string()),
        "previousVersion": prior_version,
        "previousBinaryPath": prior_binary,
        "rollback": is_rollback,
        "switchedAt": now_iso,
    })) {
        let _ = fs::write(&active_pointer_path, ptr_json).await;
    }

    #[cfg(unix)]
    {
        let current_link = state.runtime.updates_dir.join("current");
        let tmp_link = state
            .runtime
            .updates_dir
            .join(format!("current.tmp-{}", uuid::Uuid::new_v4().simple()));
        if std::os::unix::fs::symlink(&target_binary, &tmp_link).is_ok() {
            let _ = fs::rename(&tmp_link, &current_link).await;
        }
    }

    // Record prior version as rollback target for the newly activated version
    if prior_version != target_version {
        st.previous_version = Some(prior_version.clone());
        st.previous_binary_path = prior_binary.clone();
    }
    st.status = "relaunching".to_string();
    st.last_updated_at = Some(now_iso);
    st.last_error = None;
    save_updater_state(&state, &st).await?;

    let terminated_helpers = {
        let _ = state.workers.cancel_all_embedded_jobs().await;
        let term = helm_media::process_registry::terminate_tracked_processes();
        let rt = state.runtime.clone();
        let bin = target_binary.clone();
        let web = target_web_dir.clone();
        let reason = if is_rollback {
            format!("Rolling back Helm server from v{prior_version} to v{target_version}")
        } else {
            format!("Relaunching Helm server from v{prior_version} into v{target_version}")
        };
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            let _ = rt.request_restart(reason, Some(bin), web);
            if let Some(drain) = drain {
                drain.keep_paused();
            }
        });
        term
    };

    Ok(Json(json!({
        "ok": true,
        "relaunching": !dry_run,
        "dryRun": dry_run,
        "rollback": is_rollback,
        "fromVersion": prior_version,
        "targetVersion": target_version,
        "targetBinary": target_binary.to_string_lossy(),
        "drainedActiveJobs": drained_jobs_waited,
        "alignedRemoteNodes": aligned_remote_nodes,
        "terminatedHelpers": terminated_helpers,
    })))
}

fn in_update_window(hour: u32, start: u8, end: u8) -> bool {
    let (start, end) = (u32::from(start), u32::from(end));
    if start < end {
        (start..end).contains(&hour)
    } else {
        hour >= start || hour < end
    }
}

pub fn spawn_auto_update_scheduler(state: AppState) {
    if state.runtime.in_container {
        return;
    }
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(15 * 60));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            if let Err(err) = run_scheduled_update(&state).await {
                tracing::warn!(error = %err.1, "Scheduled update failed");
            }
        }
    });
}

async fn run_scheduled_update(state: &AppState) -> Result<(), ApiError> {
    let policy = load_updater_policy(state).await;
    if !policy.enabled
        || (!policy.auto_stage && !policy.auto_relaunch)
        || !in_update_window(Local::now().hour(), policy.window_start_hour, policy.window_end_hour)
        || state.runtime.restart_tx.borrow().is_some()
    {
        return Ok(());
    }
    let Ok(_operation) = state.runtime.updater_lock.try_lock() else {
        return Ok(());
    };
    let index_url = resolve_index_url(state);
    if !is_https_url(&index_url) {
        return Err(ApiError::bad_request("Scheduled updates require an HTTPS release index"));
    }
    let catalog = fetch_release_catalog(state).await?;
    let Some(current) = parse_semver_triplet(&state.version) else {
        return Ok(());
    };
    let Some(release) = catalog.releases.iter().filter(|release| {
        (policy.channel == "prerelease" || !release.prerelease)
            && release.packages.iter().any(|pkg| matches_platform(pkg, std::env::consts::OS, std::env::consts::ARCH))
    }).filter_map(|release| {
        let version = parse_semver_triplet(&release.version)?;
        (version > current).then_some((version, !release.prerelease, release))
    }).max_by_key(|(version, stable, _)| (*version, *stable)).map(|(_, _, release)| release) else {
        return Ok(());
    };

    let version = release.version.clone();
    let package = release.packages.iter().find(|pkg| {
        matches_platform(pkg, std::env::consts::OS, std::env::consts::ARCH)
    }).expect("selected release has a matching package");
    if !is_https_url(&package.url) {
        return Err(ApiError::bad_request("Scheduled updates require HTTPS release packages"));
    }

    let staged = load_updater_state(state).await;
    if staged.status == "relaunching" {
        return Ok(());
    }
    let already_staged = staged.staged_version.as_deref() == Some(version.as_str())
        && staged.staged_sha256.as_deref() == Some(package.sha256.as_str())
        && staged.staged_binary_path.as_deref().is_some_and(|path| Path::new(path).is_file());
    if !already_staged {
        if staged.staged_version.is_some() || !policy.auto_stage {
            return Ok(());
        }
        let _ = install_release(state.clone(), InstallUpdateRequest {
            version: version.clone(),
            os: None,
            arch: None,
            allow_downgrade: Some(false),
        }, Some(catalog)).await?;
    }

    if policy.auto_relaunch && in_update_window(Local::now().hour(), policy.window_start_hour, policy.window_end_hour) {
        let _ = relaunch_release(state.clone(), RelaunchRequest {
            version: Some(version),
            align_nodes: Some(policy.align_nodes_after_drain),
            ..RelaunchRequest::default()
        }).await?;
    }
    Ok(())
}

fn is_https_url(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|url| url.scheme() == "https")
}

pub async fn reset_updater_state(State(state): State<AppState>) -> ApiResult<Value> {
    let _operation = state.runtime.updater_lock.try_lock().map_err(|_| {
        ApiError::conflict("Another updater operation is in progress")
    })?;
    let mut st = load_updater_state(&state).await;
    let previous_status = st.status.clone();

    if !st.drain_paused_node_ids.is_empty() {
        state
            .workers
            .restore_paused_nodes(&st.drain_paused_node_ids)
            .await;
        st.drain_paused_node_ids.clear();
    }

    // Remove any orphaned `.part` files in `<updates_dir>/downloads`
    let mut cleaned_parts = 0usize;
    let downloads_dir = state.runtime.updates_dir.join("downloads");
    if let Ok(mut rd) = fs::read_dir(&downloads_dir).await {
        while let Ok(Some(entry)) = rd.next_entry().await {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) == Some("part")
                && fs::remove_file(&p).await.is_ok()
            {
                cleaned_parts += 1;
            }
        }
    }

    let has_valid_staged = st
        .staged_binary_path
        .as_deref()
        .is_some_and(|p| Path::new(p).is_file());
    st.status = if has_valid_staged {
        "staged".to_string()
    } else {
        st.staged_version = None;
        st.staged_binary_path = None;
        st.staged_web_dir = None;
        st.staged_sha256 = None;
        "idle".to_string()
    };
    st.last_error = None;
    st.last_updated_at = Some(Utc::now().to_rfc3339());
    save_updater_state(&state, &st).await?;

    Ok(Json(json!({
        "ok": true,
        "previousStatus": previous_status,
        "status": st.status,
        "cleanedPartFiles": cleaned_parts,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode};
    use axum::routing::get;
    use axum::Router;
    use std::sync::Arc;
    use tower::ServiceExt;

    async fn build_test_state(tmp: &Path, index_url: Option<String>, ui_port: Option<u16>) -> AppState {
        let db = helm_db::Database::connect(&tmp.join("helm.db")).await.unwrap();
        let (events_tx, _) = tokio::sync::broadcast::channel(16);
        let workers = helm_worker::WorkerManager::new(
            db.clone(),
            events_tx.clone(),
            tmp.to_path_buf(),
            "0.1.0".into(),
        )
        .await
        .unwrap();
        let wake = workers.clone();
        let watchers = crate::scanner::FolderWatchManager::new(
            db.clone(),
            events_tx.clone(),
            Arc::new(move || wake.notify_work()),
            workers.clone(),
        );
        let (restart_tx, _) = tokio::sync::watch::channel(None);
        let updates_dir = tmp.join("updates");
        std::fs::create_dir_all(&updates_dir).unwrap();
        let runtime = Arc::new(crate::runtime::RuntimeContext {
            host: "127.0.0.1".into(),
            port: 8484,
            ui_port,
            base_path: String::new(),
            home_dir: tmp.to_path_buf(),
            config_file: None,
            data_dir: tmp.to_path_buf(),
            logs_dir: tmp.join("logs"),
            cache_dir: tmp.join("cache"),
            updates_dir,
            internal_worker: true,
            in_container: false,
            container_role: None,
            update_index_url: index_url,
            tools: helm_core::ToolOverrides::default(),
            updater_lock: tokio::sync::Mutex::new(()),
            restart_tx,
            ui_restart_notify: Arc::new(tokio::sync::Notify::new()),
            ui_restart_count: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        });
        let web_dir = tmp.join("web");
        std::fs::create_dir_all(&web_dir).unwrap();
        std::fs::write(web_dir.join("version.json"), r#"{"version":"0.0.9"}"#).unwrap();

        AppState {
            auth_runtime: Default::default(),
            db,
            workers,
            watchers,
            events: events_tx,
            data_dir: tmp.to_path_buf(),
            web_dir: Some(web_dir),
            started_at: Instant::now(),
            version: "0.1.0".into(),
            login_limiter: crate::auth::LoginRateLimiter::default(),
            backups: crate::BackupCoordinator::default(),
            oidc_states: crate::oidc::OidcStateStore::default(),
            runtime,
        }
    }

    #[test]
    fn scheduled_updates_use_local_hour_windows() {
        assert!(in_update_window(2, 2, 4));
        assert!(!in_update_window(4, 2, 4));
        assert!(in_update_window(23, 22, 2));
        assert!(in_update_window(1, 22, 2));
        assert!(!in_update_window(2, 22, 2));
        assert!(in_update_window(12, 3, 3));
    }

    #[tokio::test]
    async fn updater_check_packages_checksum_install_relaunch_rollback_and_reset_end_to_end() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_v020 = b"#!/bin/sh\necho helm-0.2.0\n".to_vec();
        let sha_v020 = hex::encode(Sha256::digest(&bin_v020));
        let bin_v010 = b"#!/bin/sh\necho helm-0.1.0\n".to_vec();
        let sha_v010 = hex::encode(Sha256::digest(&bin_v010));
        let bad_sha = "0".repeat(64);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock_addr = listener.local_addr().unwrap();
        let os = std::env::consts::OS.to_string();
        let arch = std::env::consts::ARCH.to_string();

        let manifest = json!({
            "latest": "0.2.0",
            "releases": [
                {
                    "version": "0.2.0",
                    "publishedAt": "2026-12-19T12:00:00Z",
                    "prerelease": false,
                    "notes": "Release 0.2.0: coordinated upgrades and rollback.",
                    "packages": [{
                        "os": os,
                        "arch": arch,
                        "fileName": "helm-0.2.0.bin",
                        "url": format!("http://{mock_addr}/pkg/0.2.0"),
                        "sha256": sha_v020,
                        "sizeBytes": bin_v020.len(),
                        "kind": "binary"
                    }]
                },
                {
                    "version": "0.2.0-corrupt",
                    "publishedAt": "2026-12-19T11:00:00Z",
                    "prerelease": true,
                    "notes": "Corrupted package test",
                    "packages": [{
                        "os": os,
                        "arch": arch,
                        "fileName": "helm-bad.bin",
                        "url": format!("http://{mock_addr}/pkg/0.2.0"),
                        "sha256": bad_sha,
                        "sizeBytes": bin_v020.len(),
                        "kind": "binary"
                    }]
                },
                {
                    "version": "0.1.0",
                    "publishedAt": "2026-12-01T00:00:00Z",
                    "prerelease": false,
                    "notes": "Initial 0.1.0 release.",
                    "packages": [{
                        "os": os,
                        "arch": arch,
                        "fileName": "helm-0.1.0.bin",
                        "url": format!("http://{mock_addr}/pkg/0.1.0"),
                        "sha256": sha_v010,
                        "sizeBytes": bin_v010.len(),
                        "kind": "binary"
                    }]
                }
            ]
        });

        let bin2 = bin_v020.clone();
        let bin1 = bin_v010.clone();
        let mock_app = Router::new()
            .route("/manifest.json", get(move || {
                let m = manifest.clone();
                async move { Json(m) }
            }))
            .route("/pkg/0.2.0", get(move || {
                let b = bin2.clone();
                async move { b }
            }))
            .route("/pkg/0.1.0", get(move || {
                let b = bin1.clone();
                async move { b }
            }));

        let mock_task = tokio::spawn(async move {
            axum::serve(listener, mock_app).await.unwrap();
        });

        let state = build_test_state(
            tmp.path(),
            Some(format!("http://{mock_addr}/manifest.json")),
            Some(8485),
        )
        .await;
        let mut restart_rx = state.runtime.subscribe_restart();
        let app = crate::build_router(state.clone());

        // 1. Version mismatch detection
        let ver_resp = app
            .clone()
            .oneshot(Request::builder().uri("/api/v1/system/version").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(ver_resp.status(), StatusCode::OK);
        let ver_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(ver_resp.into_body(), 1024 * 1024).await.unwrap(),
        )
        .unwrap();
        assert_eq!(ver_json["serverVersion"], "0.1.0");
        assert_eq!(ver_json["webBundleVersion"], "0.0.9");
        assert_eq!(ver_json["versionMismatch"], true);

        // 2. Node version check
        let vc_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/nodes/version-check")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"nodeVersion":"2.0.0"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(vc_resp.status(), StatusCode::OK);
        let vc_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(vc_resp.into_body(), 1024 * 1024).await.unwrap(),
        )
        .unwrap();
        assert_eq!(vc_json["compatible"], false);

        // 3. Check updates without installing
        let chk_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/updater/check")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(chk_resp.status(), StatusCode::OK);
        let chk_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(chk_resp.into_body(), 1024 * 1024).await.unwrap(),
        )
        .unwrap();
        assert_eq!(chk_json["latestVersion"], "0.2.0");
        assert_eq!(chk_json["updateAvailable"], true);
        assert_eq!(chk_json["releases"].as_array().unwrap().len(), 3);

        // 4. Package index listing
        let pkg_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/updater/packages")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"version":"0.2.0"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(pkg_resp.status(), StatusCode::OK);
        let pkg_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(pkg_resp.into_body(), 1024 * 1024).await.unwrap(),
        )
        .unwrap();
        assert_eq!(pkg_json["packages"].as_array().unwrap().len(), 1);
        assert_eq!(pkg_json["packages"][0]["sha256"], sha_v020);

        // 5. Tampered checksum MUST fail install cleanly!
        let bad_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/updater/install")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"version":"0.2.0-corrupt"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);

        // 6. Valid checksum installs and stages binary
        let inst_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/updater/install")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"version":"0.2.0"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(inst_resp.status(), StatusCode::OK);
        let inst_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(inst_resp.into_body(), 1024 * 1024).await.unwrap(),
        )
        .unwrap();
        assert_eq!(inst_json["sha256Verified"], true);
        assert_eq!(inst_json["version"], "0.2.0");
        assert!(Path::new(inst_json["binaryPath"].as_str().unwrap()).is_file());

        // 7. Relaunch into staged 0.2.0 (triggers restart signal with target binary)
        let rel_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/updater/relaunch")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"version":"0.2.0"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(rel_resp.status(), StatusCode::OK);
        tokio::time::timeout(Duration::from_secs(2), restart_rx.changed())
            .await
            .expect("relaunch must trigger restart signal")
            .unwrap();
        let req_val = restart_rx.borrow().clone().unwrap();
        assert!(req_val.target_binary.unwrap().to_string_lossy().contains("0.2.0"));

        let active_pointer = state.runtime.updates_dir.join("active-release.json");
        let active_before_preview = fs::read(&active_pointer).await.unwrap();

        // 8. Rollback preview leaves the pending activation intact
        let rb_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/updater/relaunch")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"rollback":true,"dryRun":true}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(rb_resp.status(), StatusCode::OK);
        let rb_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(rb_resp.into_body(), 1024 * 1024).await.unwrap(),
        )
        .unwrap();
        assert_eq!(rb_json["rollback"], true);
        assert_eq!(rb_json["targetVersion"], "0.1.0");
        assert_eq!(rb_json["dryRun"], true);
        assert_eq!(fs::read(&active_pointer).await.unwrap(), active_before_preview);
        assert_eq!(load_updater_state(&state).await.status, "relaunching");
        assert!(!restart_rx.has_changed().unwrap());

        // Missing and incompatible migration histories must fail before restart.
        for fingerprint in [None, Some("older-schema".into())] {
            let mut incompatible = load_updater_state(&state).await;
            let old = incompatible.history.iter_mut().find(|h| h.version == "0.1.0").unwrap();
            old.schema_fingerprint = fingerprint;
            save_updater_state(&state, &incompatible).await.unwrap();
            assert!(!rollback_available(&incompatible));
            for body in [json!({"rollback":true,"dryRun":true}), json!({"version":"0.1.0","force":true})] {
                let denied = app.clone().oneshot(Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/updater/relaunch")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string())).unwrap()).await.unwrap();
                assert_eq!(denied.status(), StatusCode::CONFLICT);
            }
            assert_eq!(fs::read(&active_pointer).await.unwrap(), active_before_preview);
            assert!(!restart_rx.has_changed().unwrap());
        }

        // 9. Reset stalled update state
        let mut stalled = load_updater_state(&state).await;
        stalled.status = "downloading".into();
        stalled.last_error = Some("simulated stall".into());
        save_updater_state(&state, &stalled).await.unwrap();
        let reset_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/updater/reset")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(reset_resp.status(), StatusCode::OK);
        let reset_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(reset_resp.into_body(), 1024 * 1024).await.unwrap(),
        )
        .unwrap();
        assert_eq!(reset_json["previousStatus"], "downloading");
        assert_eq!(reset_json["status"], "staged");

        // 10. Auto-update schedule policy + process info + UI restart
        let pol_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/api/v1/updater/policy")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"enabled":true,"channel":"stable","windowStartHour":2,"windowEndHour":4,"autoStage":true,"autoRelaunch":true,"alignNodesAfterDrain":true,"rollbackPlan":{"keepPreviousVersions":3,"healthCheckTimeoutSecs":60,"autoRollbackOnFailure":true}}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(pol_resp.status(), StatusCode::OK);

        let proc_resp = app
            .clone()
            .oneshot(Request::builder().uri("/api/v1/system/processes").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(proc_resp.status(), StatusCode::OK);
        let proc_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(proc_resp.into_body(), 1024 * 1024).await.unwrap(),
        )
        .unwrap();
        assert_eq!(proc_json["server"]["pid"], std::process::id());

        let ui_resp = app
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/v1/system/restart-ui")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ui_resp.status(), StatusCode::OK);
        let ui_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(ui_resp.into_body(), 1024 * 1024).await.unwrap(),
        )
        .unwrap();
        assert_eq!(ui_json["restartCount"], 1);

        // 11. Startup reconciliation transitions relaunching -> idle once booted on target version
        let mut relaunching_state = load_updater_state(&state).await;
        relaunching_state.status = "relaunching".into();
        relaunching_state.staged_version = Some("0.2.0".into());
        save_updater_state(&state, &relaunching_state).await.unwrap();
        let mut booted_v020 = state.clone();
        booted_v020.version = "0.2.0".into();
        reconcile_state_on_startup(&booted_v020).await;
        let reconciled = load_updater_state(&booted_v020).await;
        assert_eq!(reconciled.status, "idle");
        assert!(reconciled.staged_version.is_none());

        mock_task.abort();
    }
}
