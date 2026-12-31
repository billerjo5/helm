use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{anyhow, ensure, Result};
use argon2::password_hash::rand_core::{OsRng, RngCore};
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use axum::extract::{Path as AxumPath, Request, State};
use axum::http::header::{AUTHORIZATION, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use helm_core::{
    ApiKeyRecord, ApiKeyScope, AuthStatusResponse, CreateApiKeyRequest, CreateApiKeyResponse,
    ResetUserPasswordResponse, SsoProviderStoredConfig, UserLoginMethodsView, UserRecord, UserRole,
};
use helm_db::{hash_secret_token, Database};
use hmac::{Hmac, Mac};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;
use tracing::info;

use crate::{ApiError, ApiResult, AppState};

type HmacSha256 = Hmac<Sha256>;

pub const SESSION_COOKIE_NAME: &str = "helm_session";
pub(crate) const SESSION_TTL_DAYS: i64 = 7;
const MAX_CONCURRENT_ARGON2: usize = 4;

/// Runtime authentication configuration held in `AppState` (never serialized or logged).
#[derive(Clone, Default)]
pub struct AuthRuntime {
    pub signing_secret: Option<String>,
    pub env_sso_providers: Arc<BTreeMap<String, SsoProviderStoredConfig>>,
    pub mcp_token_hash: Option<String>,
    pub mcp_env_locks: crate::mcp::McpEnvLocks,
}

impl AuthRuntime {
    pub fn with_signing_secret(signing_secret: Option<String>) -> Self {
        Self {
            signing_secret,
            env_sso_providers: Arc::new(BTreeMap::new()),
            mcp_token_hash: None,
            mcp_env_locks: crate::mcp::McpEnvLocks::default(),
        }
    }

    pub fn with_startup(
        signing_secret: Option<String>,
        env_sso_providers: BTreeMap<String, SsoProviderStoredConfig>,
    ) -> Self {
        Self {
            signing_secret,
            env_sso_providers: Arc::new(env_sso_providers),
            mcp_token_hash: None,
            mcp_env_locks: crate::mcp::McpEnvLocks::default(),
        }
    }

    pub fn with_startup_mcp(
        mut self,
        mcp_token_hash: Option<String>,
        mcp_env_locks: crate::mcp::McpEnvLocks,
    ) -> Self {
        self.mcp_token_hash = mcp_token_hash;
        self.mcp_env_locks = mcp_env_locks;
        self
    }

    /// Constant-time check for whether the request carries the independent `HELM_MCP_TOKEN`.
    pub fn matches_mcp_token(&self, headers: &HeaderMap) -> bool {
        let Some(expected_hash) = self.mcp_token_hash.as_deref() else {
            return false;
        };
        let Some(raw) = extract_api_key(headers) else {
            return false;
        };
        let provided_hash = hash_secret_token(&raw);
        provided_hash.len() == expected_hash.len()
            && bool::from(provided_hash.as_bytes().ct_eq(expected_hash.as_bytes()))
    }
}

impl std::fmt::Debug for AuthRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthRuntime")
            .field(
                "signing_secret",
                &self.signing_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "env_sso_providers",
                &self.env_sso_providers.keys().collect::<Vec<_>>(),
            )
            .field(
                "mcp_token_hash",
                &self.mcp_token_hash.as_ref().map(|_| "[REDACTED]"),
            )
            .field("mcp_env_locks", &self.mcp_env_locks)
            .finish()
    }
}

/// Optional startup authentication provisioning and recovery configuration.
/// Secrets are never logged or stored in plaintext.
#[derive(Clone, Default)]
pub struct StartupAuthConfig {
    pub auth_mode: Option<String>,
    pub auth_secret: Option<String>,
    pub admin_username: Option<String>,
    pub admin_password: Option<String>,
    pub reset_admin_password: Option<String>,
    pub api_key: Option<String>,
    pub api_key_name: Option<String>,
    pub api_key_scope: Option<String>,
    pub mcp_enabled: Option<String>,
    pub mcp_permissions: Option<String>,
    pub mcp_token: Option<String>,
}

impl std::fmt::Debug for StartupAuthConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StartupAuthConfig")
            .field("auth_mode", &self.auth_mode)
            .field("auth_secret", &self.auth_secret.as_ref().map(|_| "[REDACTED]"))
            .field("admin_username", &self.admin_username)
            .field(
                "admin_password",
                &self.admin_password.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "reset_admin_password",
                &self.reset_admin_password.as_ref().map(|_| "[REDACTED]"),
            )
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("api_key_name", &self.api_key_name)
            .field("api_key_scope", &self.api_key_scope)
            .field("mcp_enabled", &self.mcp_enabled)
            .field("mcp_permissions", &self.mcp_permissions)
            .field("mcp_token", &self.mcp_token.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

/// Parse startup MCP environment locks and independent MCP token hash.
pub fn parse_startup_mcp_runtime(
    cfg: &StartupAuthConfig,
) -> Result<(Option<String>, crate::mcp::McpEnvLocks)> {
    let mcp_token_hash = match cfg.mcp_token.as_deref().map(str::trim) {
        Some("") | None => None,
        Some(tok) => {
            ensure!(
                tok.len() >= 16,
                "HELM_MCP_TOKEN must be at least 16 characters"
            );
            Some(hash_secret_token(tok))
        }
    };
    let enabled = match cfg.mcp_enabled.as_deref().map(str::trim) {
        Some("") | None => None,
        Some(raw) => Some(crate::mcp::parse_env_bool("HELM_MCP_ENABLED", raw)?),
    };
    let permissions = match cfg.mcp_permissions.as_deref().map(str::trim) {
        Some("") | None => None,
        Some(raw) => Some(crate::mcp::parse_env_permissions(raw)?),
    };
    Ok((
        mcp_token_hash,
        crate::mcp::McpEnvLocks {
            enabled,
            permissions,
        },
    ))
}

fn secret_digest(secret: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"helm-auth-secret-v1:");
    h.update(secret.as_bytes());
    hex::encode(h.finalize())
}

pub fn sign_session_cookie_value(raw_token: &str, auth_secret: Option<&str>) -> String {
    let Some(secret) = auth_secret.map(str::trim).filter(|s| !s.is_empty()) else {
        return raw_token.to_string();
    };
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts keys of any length");
    mac.update(raw_token.as_bytes());
    let sig = hex::encode(mac.finalize().into_bytes());
    format!("{raw_token}.{sig}")
}

pub fn verify_session_cookie_value(cookie_val: &str, auth_secret: Option<&str>) -> Option<String> {
    let trimmed = cookie_val.trim();
    if trimmed.is_empty() {
        return None;
    }
    let Some(secret) = auth_secret.map(str::trim).filter(|s| !s.is_empty()) else {
        return Some(trimmed.to_string());
    };
    let (raw_token, sig_hex) = trimmed.rsplit_once('.')?;
    let provided = hex::decode(sig_hex).ok()?;
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts keys of any length");
    mac.update(raw_token.as_bytes());
    let expected = mac.finalize().into_bytes();
    if provided.len() == expected.len() && bool::from(provided.as_slice().ct_eq(expected.as_slice()))
    {
        Some(raw_token.to_string())
    } else {
        None
    }
}

pub fn parse_startup_auth_mode(raw: &str) -> Result<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "required" | "enabled" | "true" | "1" | "local" | "on" => Ok(true),
        "open" | "disabled" | "false" | "0" | "off" | "none" => Ok(false),
        other => Err(anyhow!(
            "Invalid HELM_AUTH_MODE '{other}' (expected 'required'/'enabled' or 'open'/'disabled')"
        )),
    }
}

fn parse_api_key_scope_strict(raw: &str) -> Result<ApiKeyScope> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "read" => Ok(ApiKeyScope::Read),
        "write" => Ok(ApiKeyScope::Write),
        "admin" => Ok(ApiKeyScope::Admin),
        other => Err(anyhow!(
            "Invalid HELM_API_KEY_SCOPE '{other}' (expected read, write, or admin)"
        )),
    }
}

/// Apply startup authentication environment/CLI provisioning and recovery idempotently.
/// Never logs secrets or credentials.
pub async fn apply_startup_auth_config(
    db: &Database,
    cfg: &StartupAuthConfig,
) -> Result<Option<String>> {
    // 1. Signing secret handling & rotation detection
    let active_secret = match cfg.auth_secret.as_deref().map(str::trim) {
        Some("") | None => None,
        Some(s) => {
            ensure!(
                s.len() >= 16,
                "HELM_AUTH_SECRET must be at least 16 characters"
            );
            Some(s.to_string())
        }
    };
    let prev_digest = db
        .get_setting("auth_signing_secret_digest")
        .await?
        .and_then(|v| v.as_str().map(str::to_string));

    match (&active_secret, &prev_digest) {
        (Some(sec), Some(prev)) => {
            let next = secret_digest(sec);
            if prev != &next {
                let revoked = db.revoke_all_sessions().await?;
                db.set_setting("auth_signing_secret_digest", &json!(next))
                    .await?;
                info!(
                    revoked_sessions = revoked,
                    "Authentication signing secret rotated; existing sessions revoked"
                );
            }
        }
        (Some(sec), None) => {
            let next = secret_digest(sec);
            let revoked = db.revoke_all_sessions().await?;
            db.set_setting("auth_signing_secret_digest", &json!(next))
                .await?;
            info!(
                revoked_sessions = revoked,
                "Configured persistent authentication signing secret"
            );
        }
        (None, Some(_)) => {
            // Signing secret was previously active and removed; revoke sessions signed with old secret.
            let revoked = db.revoke_all_sessions().await?;
            db.set_setting("auth_signing_secret_digest", &json!(null))
                .await?;
            if revoked > 0 {
                info!(
                    revoked_sessions = revoked,
                    "Authentication signing secret removed; existing sessions revoked"
                );
            }
        }
        (None, None) => {}
    }

    // 2. Forgotten administrator password recovery at startup
    let preferred_admin = cfg
        .admin_username
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut recovered_admin = false;
    if let Some(raw_reset) = cfg
        .reset_admin_password
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let recovery_pw = if matches!(
            raw_reset.to_ascii_lowercase().as_str(),
            "true" | "1" | "yes"
        ) {
            cfg.admin_password
                .as_deref()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    anyhow!(
                        "HELM_RESET_ADMIN_PASSWORD=true requires HELM_ADMIN_PASSWORD to supply the replacement password"
                    )
                })?
        } else if matches!(
            raw_reset.to_ascii_lowercase().as_str(),
            "false" | "0" | "no"
        ) {
            ""
        } else {
            raw_reset
        };
        if !recovery_pw.is_empty() {
            validate_password(recovery_pw).map_err(|e| anyhow!("HELM_RESET_ADMIN_PASSWORD: {e}"))?;
            if let Some(uname) = preferred_admin {
                validate_username(uname).map_err(|e| anyhow!("HELM_ADMIN_USERNAME: {e}"))?;
            }
            let hash = hash_password(recovery_pw.to_string()).await?;
            let recovered = db.recover_admin_password(preferred_admin, &hash).await?;
            recovered_admin = true;
            info!(
                username = %recovered.username,
                "Recovered administrator password via startup configuration; existing sessions revoked"
            );
        }
    }

    // 3. Initial administrator seeding (ONLY when zero users exist; preserves later password changes)
    if !recovered_admin {
        if let Some(seed_pw) = cfg
            .admin_password
            .as_deref()
            .filter(|s| !s.is_empty())
        {
            if db.count_users().await? == 0 {
                let uname = validate_username(preferred_admin.unwrap_or("admin"))
                    .map_err(|e| anyhow!("HELM_ADMIN_USERNAME: {e}"))?;
                validate_password(seed_pw).map_err(|e| anyhow!("HELM_ADMIN_PASSWORD: {e}"))?;
                let hash = hash_password(seed_pw.to_string()).await?;
                if let Some(created) = db.create_initial_admin_user(&uname, &hash).await? {
                    info!(
                        username = %created.username,
                        "Seeded initial administrator account from startup configuration"
                    );
                }
            }
        }
    }

    // 4. Explicit startup auth mode override
    if let Some(mode_raw) = cfg
        .auth_mode
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let required = parse_startup_auth_mode(mode_raw)?;
        db.set_auth_enabled(required).await?;
        info!(
            auth_enabled = required,
            "Applied startup authentication mode"
        );
    }

    // 5. Preconfigured server API key
    if let Some(raw_key) = cfg
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let key_name = cfg
            .api_key_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Startup API Key");
        let scope = match cfg
            .api_key_scope
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(s) => parse_api_key_scope_strict(s)?,
            None => ApiKeyScope::Admin,
        };
        let rec = db.upsert_startup_api_key(key_name, raw_key, scope).await?;
        let key_hash = hash_secret_token(raw_key);
        db.clear_env_managed_api_keys(Some(&key_hash)).await?;
        info!(
            name = %rec.name,
            scope = rec.scope.as_str(),
            "Provisioned environment-managed server API key"
        );
    } else {
        db.clear_env_managed_api_keys(None).await?;
    }

    Ok(active_secret)
}

pub fn generate_temporary_password() -> String {
    // Unambiguous printable characters (20 chars => ~118 bits of entropy).
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789!@#$%&*";
    let mut out = String::with_capacity(20);
    let mut buf = [0u8; 32];
    while out.len() < 20 {
        OsRng.fill_bytes(&mut buf);
        for &b in &buf {
            let max_valid = (256 / ALPHABET.len()) * ALPHABET.len();
            if (b as usize) < max_valid {
                out.push(ALPHABET[(b as usize) % ALPHABET.len()] as char);
                if out.len() == 20 {
                    break;
                }
            }
        }
    }
    out
}

fn argon2_semaphore() -> &'static Semaphore {
    static SEM: OnceLock<Semaphore> = OnceLock::new();
    SEM.get_or_init(|| Semaphore::new(MAX_CONCURRENT_ARGON2))
}

#[derive(Debug, Clone)]
pub struct AuthIdentity {
    pub user: Option<UserRecord>,
    pub scope: ApiKeyScope,
    pub via_cookie: bool,
    pub session_token_hash: Option<String>,
    pub auth_method: String,
    pub auth_provider: Option<String>,
}

/// Bounded in-memory sliding-window login attempt limiter with atomic reservation.
/// - Per-user buckets are only created for real existing user accounts and NEVER evict unexpired
///   entries, preventing an attacker from resetting a target's rate limit by flooding invented
///   usernames.
/// - Unknown usernames share a dedicated fixed bucket so memory stays strictly bounded.
#[derive(Clone, Default)]
pub struct LoginRateLimiter {
    attempts: Arc<Mutex<HashMap<String, Vec<Instant>>>>,
    unknown_attempts: Arc<Mutex<Vec<Instant>>>,
}

impl LoginRateLimiter {
    const WINDOW: Duration = Duration::from_secs(300);
    const MAX_ATTEMPTS: usize = 10;
    const MAX_UNKNOWN_ATTEMPTS: usize = 30;
    const MAX_TRACKED_KEYS: usize = 2048;

    /// Atomically reserve an attempt slot for an existing account `key`. Returns `false` if
    /// rate-limited or if capacity is exhausted by unexpired entries (never evicting unexpired
    /// buckets). Call `clear(key)` on successful login.
    pub fn try_reserve(&self, key: &str) -> bool {
        let Ok(mut map) = self.attempts.lock() else {
            return true;
        };
        let now = Instant::now();

        if map.len() >= Self::MAX_TRACKED_KEYS && !map.contains_key(key) {
            // Only prune genuinely expired buckets; never evict active limits
            map.retain(|_, times| {
                times.retain(|t| now.duration_since(*t) < Self::WINDOW);
                !times.is_empty()
            });
            if map.len() >= Self::MAX_TRACKED_KEYS {
                return false;
            }
        }

        let entry = map.entry(key.to_string()).or_default();
        entry.retain(|t| now.duration_since(*t) < Self::WINDOW);
        if entry.len() >= Self::MAX_ATTEMPTS {
            return false;
        }
        entry.push(now);
        true
    }

    /// Track failed login attempts for non-existent usernames in a single fixed bucket without
    /// allocating per-username entries.
    pub fn try_reserve_unknown(&self) -> bool {
        let Ok(mut times) = self.unknown_attempts.lock() else {
            return true;
        };
        let now = Instant::now();
        times.retain(|t| now.duration_since(*t) < Self::WINDOW);
        if times.len() >= Self::MAX_UNKNOWN_ATTEMPTS {
            return false;
        }
        times.push(now);
        true
    }

    pub fn clear(&self, key: &str) {
        if let Ok(mut map) = self.attempts.lock() {
            map.remove(key);
        }
    }
}

pub fn validate_username(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.len() < 3 || trimmed.len() > 64 {
        return Err("Username must be between 3 and 64 characters".into());
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err("Username may only contain letters, digits, '.', '_' and '-'".into());
    }
    Ok(trimmed.to_string())
}

pub fn validate_password(raw: &str) -> Result<(), String> {
    if raw.len() < 8 {
        return Err("Password must be at least 8 characters".into());
    }
    if raw.len() > 128 {
        return Err("Password must be at most 128 characters".into());
    }
    Ok(())
}

pub async fn hash_password(password: String) -> Result<String> {
    let _permit = argon2_semaphore()
        .acquire()
        .await
        .map_err(|_| anyhow!("Password hashing queue closed"))?;
    tokio::task::spawn_blocking(move || {
        let salt = SaltString::generate(&mut OsRng);
        Argon2::default()
            .hash_password(password.as_bytes(), &salt)
            .map(|h| h.to_string())
            .map_err(|e| anyhow!("Password hashing failed: {e}"))
    })
    .await?
}

pub async fn verify_password(password: String, hash: String) -> Result<bool> {
    let _permit = argon2_semaphore()
        .acquire()
        .await
        .map_err(|_| anyhow!("Password verification queue closed"))?;
    tokio::task::spawn_blocking(move || {
        let parsed = PasswordHash::new(&hash)
            .map_err(|e| anyhow!("Invalid stored password hash: {e}"))?;
        Ok(Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok())
    })
    .await?
}

pub fn extract_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    for val in headers.get_all(COOKIE) {
        let Ok(s) = val.to_str() else { continue };
        for part in s.split(';') {
            let mut kv = part.trim().splitn(2, '=');
            let k = kv.next()?.trim();
            let v = kv.next()?.trim();
            if k == name && !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

pub fn extract_api_key(headers: &HeaderMap) -> Option<String> {
    if let Some(v) = headers.get("x-api-key").and_then(|h| h.to_str().ok()) {
        let trimmed = v.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if let Some(auth) = headers.get(AUTHORIZATION).and_then(|h| h.to_str().ok()) {
        if let Some(tok) = auth.trim().strip_prefix("Bearer ") {
            let trimmed = tok.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

pub(crate) fn is_https_request(headers: &HeaderMap) -> bool {
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("https"))
}

pub(crate) fn build_session_cookie(base: &str, token: &str, max_age_secs: i64, secure: bool) -> HeaderValue {
    let mut s = format!(
        "{SESSION_COOKIE_NAME}={token}; HttpOnly; SameSite=Lax; Path={base}/; Max-Age={max_age_secs}"
    );
    if secure {
        s.push_str("; Secure");
    }
    HeaderValue::from_str(&s).unwrap_or_else(|_| {
        HeaderValue::from_static("helm_session=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0")
    })
}

pub(crate) fn build_signed_session_cookie(
    state: &AppState,
    raw_token: &str,
    max_age_secs: i64,
    secure: bool,
) -> HeaderValue {
    let val = if raw_token.is_empty() {
        String::new()
    } else {
        sign_session_cookie_value(raw_token, state.auth_runtime.signing_secret.as_deref())
    };
    build_session_cookie(&state.runtime.base_path, &val, max_age_secs, secure)
}

fn role_to_scope(role: UserRole) -> ApiKeyScope {
    match role {
        UserRole::Admin => ApiKeyScope::Admin,
        UserRole::Operator => ApiKeyScope::Write,
        UserRole::Viewer => ApiKeyScope::Read,
    }
}

fn is_public_api_path(path: &str) -> bool {
    let p = path.strip_prefix("/api/v1").unwrap_or(path);
    matches!(
        p,
        "/auth/status"
            | "/auth/setup"
            | "/auth/login"
            | "/auth/logout"
            | "/auth/oidc/login"
            | "/auth/oidc/callback"
            | "/auth/sso/providers/public"
            | "/nodes/ws"
    ) || p.starts_with("/relay/jobs/")
        || is_public_sso_flow_path(p)
}

fn is_public_sso_flow_path(norm_path: &str) -> bool {
    let Some(rest) = norm_path.strip_prefix("/auth/sso/") else {
        return false;
    };
    let mut parts = rest.split('/');
    let Some(provider) = parts.next() else {
        return false;
    };
    let Some(action) = parts.next() else {
        return false;
    };
    !provider.is_empty()
        && provider != "providers"
        && matches!(action, "login" | "callback")
        && parts.next().is_none()
}

fn is_user_self_service_path(norm_path: &str) -> bool {
    if matches!(
        norm_path,
        "/auth/change-password"
            | "/auth/me/login-methods"
            | "/auth/password-login/disable"
            | "/auth/password-login/enable"
    ) {
        return true;
    }
    if let Some(rest) = norm_path.strip_prefix("/auth/sso/") {
        let mut parts = rest.split('/');
        if let (Some(provider), Some(action), None) = (parts.next(), parts.next(), parts.next()) {
            return !provider.is_empty()
                && provider != "providers"
                && matches!(action, "link" | "unlink");
        }
    }
    false
}

fn is_admin_only_path(path: &str, method: &Method) -> bool {
    let p = path.strip_prefix("/api/v1").unwrap_or(path);
    if p.starts_with("/tdarr/") {
        return true;
    }
    if p.starts_with("/files/") && (p.ends_with("/download") || p.ends_with("/move")) {
        return true;
    }
    if p.starts_with("/nodes/") && (p.ends_with("/restart") || p.ends_with("/disconnect")) {
        return true;
    }
    if p.starts_with("/auth/users")
        || p.starts_with("/auth/api-keys")
        || p == "/auth/mode"
        || p == "/auth/oidc/config"
        || (p.starts_with("/auth/sso/providers") && p != "/auth/sso/providers/public")
        || p == "/nodes/tokens"
        || p.starts_with("/nodes/tokens/")
    {
        return true;
    }
    // Every database backup endpoint (create, list, download, delete, restore) is strictly admin-only
    // because backups contain password hashes, API key hashes, and integration credentials.
    if p == "/system/cache"
        || p == "/system/onboarding"
        || p.starts_with("/system/onboarding/")
        || p == "/system/backup"
        || p == "/system/backups"
        || p.starts_with("/system/backups/")
        || p == "/system/restart"
        || p == "/system/restart-ui"
        || p.starts_with("/updater/")
    {
        return true;
    }
    // System diagnostics, DB status/smoke/export, and process listings are strictly admin-only.
    if p == "/system/debug"
        || p.starts_with("/system/debug/")
        || p == "/system/db-status"
        || p == "/system/db-smoke"
        || p == "/system/db-export"
        || p == "/system/processes"
        || p == "/api/v2/get-db-statuses"
        || p == "/api/v2/debug"
        || p.starts_with("/api/v2/debug-vars/")
        || p == "/api/v2/rust/db-smoke"
        || p == "/api/v2/cruddb"
    {
        return true;
    }
    if p == "/stats/space-saved" && *method == Method::POST {
        return true;
    }
    if (p == "/stats/reset-hidden" || p == "/stats/reset-range") && *method == Method::POST {
        return true;
    }
    if (p == "/system/settings" || p == "/system/variables") && *method != Method::GET {
        return true;
    }
    if p == "/plugins/repository" || (p.starts_with("/plugins") && *method != Method::GET) {
        return true;
    }
    // Credential-bearing integration edits/tests are admin-only so write/operator roles cannot
    // retarget an existing integration URL to harvest masked secrets.
    if (p.starts_with("/integrations") || p.starts_with("/notifications")) && *method != Method::GET {
        return true;
    }
    // MCP settings updates and remote server management (credentials/URLs) are strictly admin-only.
    if (p == "/mcp/settings" && *method != Method::GET)
        || p == "/api/v2/admin/mcp-settings"
        || ((p == "/servers" || p.starts_with("/servers/"))
            && p != "/servers/summary"
            && *method != Method::GET)
    {
        return true;
    }
    false
}

fn is_mcp_token_allowed_path(norm_path: &str, method: &Method) -> bool {
    (matches!(norm_path, "/mcp" | "/api/v2/mcp") && *method == Method::POST)
        || (matches!(norm_path, "/mcp/settings" | "/api/v2/mcp-settings") && *method == Method::GET)
}

fn scope_permits(scope: ApiKeyScope, method: &Method, path: &str) -> bool {
    let p = path.strip_prefix("/api/v1").unwrap_or(path);
    match scope {
        ApiKeyScope::Admin => true,
        ApiKeyScope::Write => !is_admin_only_path(p, method),
        ApiKeyScope::Read => {
            if matches!(
                p,
                "/api/v2/is-server-alive"
                    | "/api/v2/get-time-now"
                    | "/system/time"
                    | "/mcp"
                    | "/api/v2/mcp"
            ) && *method == Method::POST
            {
                return true;
            }
            if *method != Method::GET && *method != Method::HEAD {
                return false;
            }
            // Read-scoped keys/viewers cannot read admin-only user/api-key/SSO/OIDC/node-token/backup/diagnostics
            // endpoints or enumerate host filesystem paths.
            !(is_admin_only_path(p, method)
                || p.starts_with("/auth/users")
                || p.starts_with("/auth/api-keys")
                || p == "/auth/oidc/config"
                || (p.starts_with("/auth/sso/providers") && p != "/auth/sso/providers/public")
                || p == "/nodes/tokens"
                || p.starts_with("/nodes/tokens/")
                || p == "/fs/list"
                || p == "/fs/check"
                || p.starts_with("/system/backups")
                || p == "/system/debug"
                || p.starts_with("/system/debug/")
                || p == "/system/db-status"
                || p == "/system/db-smoke"
                || p == "/system/processes"
                || p == "/api/v2/rust/db-smoke")
        }
    }
}

fn check_same_origin(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(ORIGIN).and_then(|v| v.to_str().ok()) else {
        return true;
    };
    let Some(host) = headers.get(HOST).and_then(|v| v.to_str().ok()) else {
        return true;
    };
    let origin_host = origin
        .trim()
        .strip_prefix("https://")
        .or_else(|| origin.trim().strip_prefix("http://"))
        .map(|rest| rest.split('/').next().unwrap_or(""))
        .unwrap_or("");
    origin_host.eq_ignore_ascii_case(host.trim())
}

pub async fn resolve_request_identity(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Option<AuthIdentity>> {
    if let Some(raw_key) = extract_api_key(headers) {
        if let Some(key) = state.db.validate_api_key(&raw_key).await? {
            return Ok(Some(AuthIdentity {
                user: None,
                scope: key.scope,
                via_cookie: false,
                session_token_hash: None,
                auth_method: "api_key".to_string(),
                auth_provider: None,
            }));
        }
        return Ok(None);
    }
    if let Some(cookie_val) = extract_cookie(headers, SESSION_COOKIE_NAME) {
        if let Some(sess_tok) =
            verify_session_cookie_value(&cookie_val, state.auth_runtime.signing_secret.as_deref())
        {
            if let Some(sess) = state.db.validate_session_with_meta(&sess_tok).await? {
                return Ok(Some(AuthIdentity {
                    scope: role_to_scope(sess.user.role),
                    user: Some(sess.user),
                    via_cookie: true,
                    session_token_hash: Some(hash_secret_token(&sess_tok)),
                    auth_method: sess.auth_method,
                    auth_provider: sess.auth_provider,
                }));
            }
        }
    }
    Ok(None)
}

/// Axum middleware protecting `/api/v1/*` whenever local authentication is enabled.
/// When zero users exist (or auth is disabled), all requests pass through transparently.
pub async fn auth_middleware(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    // Axum strips the nesting prefix from req.uri(). Use the original route
    // so compatibility aliases receive the same checks as native endpoints.
    let path = req
        .extensions()
        .get::<axum::extract::OriginalUri>()
        .map(|uri| uri.0.path().strip_prefix(state.runtime.base_path.as_str()).unwrap_or(uri.0.path()))
        .unwrap_or(req.uri().path())
        .to_owned();
    let method = req.method().clone();

    let normalized = path.strip_prefix("/api/v1").unwrap_or(&path);
    if method != Method::OPTIONS {
        if state.auth_runtime.matches_mcp_token(req.headers())
            && !is_mcp_token_allowed_path(normalized, &method)
        {
            return ApiError::forbidden("This token is restricted to MCP").into_response();
        }
        if matches!(normalized, "/mcp" | "/api/v2/mcp") && !check_same_origin(req.headers()) {
            return ApiError::forbidden("Cross-origin MCP request rejected").into_response();
        }
    }
    if is_public_api_path(&path) || method == Method::OPTIONS {
        return next.run(req).await;
    }

    let auth_enabled = match state.db.is_auth_enabled().await {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("Auth state error: {e}") })),
            )
                .into_response();
        }
    };

    if !auth_enabled {
        if is_mcp_token_allowed_path(normalized, &method)
            && state.auth_runtime.mcp_token_hash.is_some()
            && !state.auth_runtime.matches_mcp_token(req.headers())
            && method == Method::POST
        {
            return ApiError(StatusCode::UNAUTHORIZED, "MCP token required".into()).into_response();
        }
        return next.run(req).await;
    }

    let norm_path = path.strip_prefix("/api/v1").unwrap_or(&path);

    let identity = match resolve_request_identity(&state, req.headers()).await {
        Ok(Some(id)) => id,
        Ok(None) => {
            if is_mcp_token_allowed_path(norm_path, &method)
                && state.auth_runtime.matches_mcp_token(req.headers())
            {
                AuthIdentity {
                    user: None,
                    scope: ApiKeyScope::Read,
                    via_cookie: false,
                    session_token_hash: None,
                    auth_method: "mcp_token".to_string(),
                    auth_provider: None,
                }
            } else {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({ "error": "Authentication required" })),
                )
                    .into_response();
            }
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("Auth check failed: {e}") })),
            )
                .into_response();
        }
    };

    // CSRF guard on state-changing cookie-authenticated requests
    if identity.via_cookie
        && !matches!(method, Method::GET | Method::HEAD | Method::OPTIONS)
        && !check_same_origin(req.headers())
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "Cross-origin state-changing request rejected" })),
        )
            .into_response();
    }

    // If an administrator issued a temporary password, force the user to change it before using
    // any other protected endpoint.
    if identity
        .user
        .as_ref()
        .is_some_and(|u| u.must_change_password)
        && !matches!(norm_path, "/auth/change-password" | "/auth/verify")
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "Password change required before continuing",
                "mustChangePassword": true
            })),
        )
            .into_response();
    }

    let permitted = if is_user_self_service_path(norm_path) && identity.user.is_some() {
        true
    } else {
        scope_permits(identity.scope, &method, norm_path)
    };

    if !permitted {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "Insufficient permissions for this endpoint" })),
        )
            .into_response();
    }

    req.extensions_mut().insert(identity);
    next.run(req).await
}

// ─── Auth HTTP Handlers ──────────────────────────────────────────────────────

pub async fn verify_auth_token(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<serde_json::Value> {
    let auth_enabled = state.db.is_auth_enabled().await?;
    let identity = resolve_request_identity(&state, &headers).await?;
    if auth_enabled && identity.is_none() {
        return Err(ApiError(
            StatusCode::UNAUTHORIZED,
            "Authentication required".into(),
        ));
    }
    Ok(Json(match identity {
        Some(id) => json!({
            "valid": true,
            "authEnabled": auth_enabled,
            "authMethod": id.auth_method,
            "authProvider": id.auth_provider,
            "scope": id.scope,
            "user": id.user,
        }),
        None => json!({
            "valid": true,
            "authEnabled": false,
            "authMethod": "open",
            "authProvider": null,
            "scope": "admin",
            "user": null,
        }),
    }))
}

pub async fn get_auth_status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<AuthStatusResponse> {
    let has_users = state.db.count_users().await? > 0;
    let auth_enabled = state.db.is_auth_enabled().await?;
    let identity = resolve_request_identity(&state, &headers).await?;
    let all_providers = crate::oidc::effective_sso_providers(&state)
        .await
        .unwrap_or_default();
    let sso_providers = crate::oidc::public_sso_providers_from(&all_providers);
    let legacy_oidc = all_providers.iter().find(|(p, _)| p.id == "oidc");
    let oidc_enabled = legacy_oidc
        .map(|(p, _)| p.enabled && p.allow_new_signins && p.is_configured())
        .unwrap_or(false);
    let oidc_provider_name = if oidc_enabled {
        legacy_oidc.map(|(p, _)| p.display_name.clone())
    } else {
        None
    };

    let auth_method = identity.as_ref().map(|i| i.auth_method.clone());
    let auth_provider = identity.as_ref().and_then(|i| i.auth_provider.clone());
    let auth_provider_name = auth_provider.as_deref().map(|pid| {
        all_providers
            .iter()
            .find(|(p, _)| p.id.eq_ignore_ascii_case(pid))
            .map(|(p, _)| p.display_name.clone())
            .unwrap_or_else(|| pid.to_string())
    });

    Ok(Json(AuthStatusResponse {
        auth_enabled,
        has_users,
        authenticated: !auth_enabled || identity.is_some(),
        user: identity.and_then(|i| i.user),
        auth_method,
        auth_provider,
        auth_provider_name,
        oidc_enabled,
        oidc_provider_name,
        sso_providers,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthCredentialsPayload {
    pub username: String,
    pub password: String,
}

pub async fn setup_initial_admin(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<AuthCredentialsPayload>,
) -> std::result::Result<Response, ApiError> {
    if state.auth_runtime.matches_mcp_token(&headers) {
        return Err(ApiError::forbidden(
            "Seeded MCP token cannot initialize administrator credentials",
        ));
    }
    // Reject immediately before incurring Argon2 CPU cost if setup is already complete
    // (atomic DB transaction check below still prevents concurrent setup races).
    if state.db.count_users().await? > 0 {
        return Err(ApiError::conflict(
            "Initial admin account already exists; please sign in instead",
        ));
    }
    let username = validate_username(&body.username).map_err(ApiError::bad_request)?;
    validate_password(&body.password).map_err(ApiError::bad_request)?;
    let hash = hash_password(body.password).await?;

    let Some(user) = state.db.create_initial_admin_user(&username, &hash).await? else {
        return Err(ApiError::conflict(
            "Initial admin account already exists; please sign in instead",
        ));
    };

    let session_token = state.db.create_session(&user.id, SESSION_TTL_DAYS).await?;
    let cookie = build_signed_session_cookie(
        &state,
        &session_token,
        SESSION_TTL_DAYS * 86400,
        is_https_request(&headers),
    );
    let mut resp = Json(json!({
        "ok": true,
        "user": user,
    }))
    .into_response();
    resp.headers_mut().insert(SET_COOKIE, cookie);
    Ok(resp)
}

pub async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<AuthCredentialsPayload>,
) -> std::result::Result<Response, ApiError> {
    let username = body.username.trim();
    if username.is_empty() || username.len() > 64 || body.password.is_empty() || body.password.len() > 128 {
        return Err(ApiError(
            StatusCode::UNAUTHORIZED,
            "Invalid username or password".into(),
        ));
    }
    let Some(uwp) = state.db.get_user_by_username_with_password(username).await? else {
        if !state.login_limiter.try_reserve_unknown() {
            return Err(ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "Too many failed login attempts; please wait a few minutes".into(),
            ));
        }
        return Err(ApiError(
            StatusCode::UNAUTHORIZED,
            "Invalid username or password".into(),
        ));
    };

    let rl_key = uwp.user.id.clone();
    // Atomically reserve attempt slot BEFORE Argon2 verification so concurrent bursts cannot
    // bypass the rate limit, keyed by real user ID so invented usernames can never evict it.
    if !state.login_limiter.try_reserve(&rl_key) {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many failed login attempts; please wait a few minutes".into(),
        ));
    }

    let verified_hash = uwp.password_hash.clone();
    let valid = verify_password(body.password, uwp.password_hash)
        .await
        .unwrap_or(false);
    if !valid {
        return Err(ApiError(
            StatusCode::UNAUTHORIZED,
            "Invalid username or password".into(),
        ));
    }

    // Atomically issue session only if password_hash has not changed concurrently
    let Some(session_token) = state
        .db
        .create_session_if_password_matches(&uwp.user.id, &verified_hash, SESSION_TTL_DAYS)
        .await?
    else {
        return Err(ApiError(
            StatusCode::UNAUTHORIZED,
            "Credentials changed during sign-in; please try again".into(),
        ));
    };

    state.login_limiter.clear(&rl_key);
    let cookie = build_signed_session_cookie(
        &state,
        &session_token,
        SESSION_TTL_DAYS * 86400,
        is_https_request(&headers),
    );
    let mut resp = Json(json!({
        "ok": true,
        "user": uwp.user,
    }))
    .into_response();
    resp.headers_mut().insert(SET_COOKIE, cookie);
    Ok(resp)
}

pub async fn logout(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> std::result::Result<Response, ApiError> {
    if let Some(cookie_val) = extract_cookie(&headers, SESSION_COOKIE_NAME) {
        if let Some(tok) =
            verify_session_cookie_value(&cookie_val, state.auth_runtime.signing_secret.as_deref())
        {
            let _ = state.db.delete_session_by_token(&tok).await;
        }
    }
    let cookie = build_session_cookie(&state.runtime.base_path, "", 0, is_https_request(&headers));
    let mut resp = Json(json!({ "ok": true })).into_response();
    resp.headers_mut().insert(SET_COOKIE, cookie);
    Ok(resp)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangePasswordPayload {
    pub current_password: String,
    pub new_password: String,
}

pub async fn change_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<ChangePasswordPayload>,
) -> ApiResult<serde_json::Value> {
    validate_password(&body.new_password).map_err(ApiError::bad_request)?;
    let identity = resolve_request_identity(&state, &headers)
        .await?
        .ok_or_else(|| ApiError(StatusCode::UNAUTHORIZED, "Authentication required".into()))?;
    let user = identity
        .user
        .ok_or_else(|| ApiError::bad_request("Password change requires a user session"))?;

    let uwp = state
        .db
        .get_user_by_id_with_password(&user.id)
        .await?
        .ok_or_else(|| ApiError::not_found("User not found"))?;
    let valid = verify_password(body.current_password, uwp.password_hash)
        .await
        .unwrap_or(false);
    if !valid {
        return Err(ApiError(
            StatusCode::UNAUTHORIZED,
            "Current password is incorrect".into(),
        ));
    }

    let new_hash = hash_password(body.new_password).await?;
    state
        .db
        .update_user_password(&user.id, &new_hash, identity.session_token_hash.as_deref())
        .await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToggleAuthPayload {
    pub enabled: bool,
    pub password: Option<String>,
}

pub async fn set_auth_mode(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<ToggleAuthPayload>,
) -> ApiResult<serde_json::Value> {
    if state.db.count_users().await? == 0 {
        return Err(ApiError::bad_request(
            "Create an initial admin user via /api/v1/auth/setup first",
        ));
    }
    if !body.enabled {
        // Confirm password when disabling authentication if a user session is active
        if let Some(id) = resolve_request_identity(&state, &headers).await? {
            if let Some(user) = id.user {
                let pw = body
                    .password
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ApiError::bad_request("Confirm your password to disable authentication")
                    })?;
                let uwp = state
                    .db
                    .get_user_by_id_with_password(&user.id)
                    .await?
                    .ok_or_else(|| ApiError::not_found("User not found"))?;
                if !verify_password(pw.to_string(), uwp.password_hash)
                    .await
                    .unwrap_or(false)
                {
                    return Err(ApiError(StatusCode::UNAUTHORIZED, "Incorrect password".into()));
                }
            }
        }
    }
    state.db.set_auth_enabled(body.enabled).await?;
    Ok(Json(json!({ "ok": true, "authEnabled": body.enabled })))
}

pub async fn list_users(State(state): State<AppState>) -> ApiResult<Vec<UserRecord>> {
    Ok(Json(state.db.list_users().await?))
}

#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SsoAssignmentInput {
    pub provider_id: String,
    pub email: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateUserPayload {
    pub username: String,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default = "default_operator_role")]
    pub role: UserRole,
    #[serde(default)]
    pub password_login_enabled: Option<bool>,
    #[serde(default)]
    pub sso_only: bool,
    #[serde(default)]
    pub sso_assignments: Vec<SsoAssignmentInput>,
}

fn default_operator_role() -> UserRole {
    UserRole::Operator
}

pub async fn create_user(
    State(state): State<AppState>,
    Json(body): Json<CreateUserPayload>,
) -> ApiResult<UserRecord> {
    let username = validate_username(&body.username).map_err(ApiError::bad_request)?;
    if state
        .db
        .get_user_by_username_with_password(&username)
        .await?
        .is_some()
    {
        return Err(ApiError::conflict(format!(
            "Username '{username}' already exists"
        )));
    }
    let want_password = !body.sso_only && body.password_login_enabled.unwrap_or(true);
    let password_hash = if want_password {
        let raw_pw = body
            .password
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ApiError::bad_request("Password is required when local password login is enabled"))?;
        validate_password(raw_pw).map_err(ApiError::bad_request)?;
        Some(hash_password(raw_pw.to_string()).await?)
    } else {
        None
    };

    let assignments: Vec<(String, String)> = body
        .sso_assignments
        .into_iter()
        .map(|a| (a.provider_id, a.email))
        .collect();

    if password_hash.is_none() && assignments.is_empty() {
        return Err(ApiError::bad_request(
            "An account without a local password must have at least one SSO provider email assignment",
        ));
    }

    let user = if !body.sso_only && assignments.is_empty() {
        state
            .db
            .create_user(&username, password_hash.as_deref().unwrap_or("!oidc-only"), body.role)
            .await?
    } else {
        state
            .db
            .create_user_with_login_methods(
                &username,
                password_hash.as_deref(),
                body.role,
                body.sso_only,
                &assignments,
            )
            .await
            .map_err(|e| ApiError::bad_request(e.to_string()))?
    };
    Ok(Json(user))
}

pub async fn delete_user(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<serde_json::Value> {
    match state.db.delete_user(&id).await {
        Ok(true) => Ok(Json(json!({ "deleted": true }))),
        Ok(false) => Err(ApiError::not_found("User not found")),
        Err(e) => Err(ApiError::bad_request(e.to_string())),
    }
}

pub async fn list_api_keys(State(state): State<AppState>) -> ApiResult<Vec<ApiKeyRecord>> {
    Ok(Json(state.db.list_api_keys().await?))
}

pub async fn create_api_key(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreateApiKeyRequest>,
) -> ApiResult<CreateApiKeyResponse> {
    let created_by = resolve_request_identity(&state, &headers)
        .await?
        .and_then(|i| i.user)
        .map(|u| u.id);
    let created = state
        .db
        .create_api_key(req, created_by.as_deref())
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    Ok(Json(created))
}

pub async fn delete_api_key(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<serde_json::Value> {
    let ok = state
        .db
        .delete_api_key(&id)
        .await
        .map_err(ApiError::conflict)?;
    if !ok {
        return Err(ApiError::not_found("API key not found"));
    }
    Ok(Json(json!({ "deleted": true })))
}

#[cfg(test)]
mod recovery_access_tests {
    use super::*;

    #[test]
    fn media_transfers_and_cache_admin_are_restricted() {
        for (path,method) in [
            ("/api/v1/system/cache", Method::GET),
            ("/api/v1/system/cache", Method::POST),
            ("/tdarr/status", Method::GET),
            ("/api/v1/tdarr/preview", Method::POST),
            ("/tdarr/apply", Method::POST),
            ("/tdarr/undo", Method::POST),
            ("/files/123/download", Method::GET),
            ("/files/123/download", Method::HEAD),
            ("/files/123/move", Method::POST),
        ] {
            assert!(!scope_permits(ApiKeyScope::Read, &method, path));
            assert!(!scope_permits(ApiKeyScope::Write, &method, path));
            assert!(scope_permits(ApiKeyScope::Admin, &method, path));
        }
        assert!(scope_permits(ApiKeyScope::Read, &Method::GET, "/staging/selection"));
        assert!(!scope_permits(ApiKeyScope::Read, &Method::POST, "/files/bulk"));
    }
}

#[cfg(test)]
#[test]
fn catalog_paths_and_runtime_execution_require_an_admin() {
    for scope in [ApiKeyScope::Read, ApiKeyScope::Write] {
        for (path, method) in [
            ("/plugins/repository", Method::GET),
            ("/plugins/repository", Method::POST),
            ("/plugins/abc/details", Method::POST),
            ("/plugins/stacks/abc", Method::PUT),
        ] {
            assert!(!scope_permits(scope, &method, path));
            assert!(scope_permits(ApiKeyScope::Admin, &method, path));
        }
        assert!(scope_permits(scope, &Method::GET, "/plugins/registry"));
    }
}

#[derive(Deserialize)]
pub struct RoleUpdate {
    role: UserRole,
}

pub async fn set_user_role(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<RoleUpdate>,
) -> ApiResult<UserRecord> {
    let user = state
        .db
        .set_user_role(&id, body.role)
        .await
        .map_err(ApiError::conflict)?
        .ok_or_else(|| ApiError::not_found("User not found"))?;
    Ok(Json(user))
}

pub async fn get_user(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<UserRecord> {
    let user = state
        .db
        .get_user_by_id_with_password(&id)
        .await?
        .ok_or_else(|| ApiError::not_found("User not found"))?;
    Ok(Json(user.user))
}

pub async fn login_methods(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<serde_json::Value> {
    Ok(Json(
        state
            .db
            .login_methods(&id)
            .await?
            .ok_or_else(|| ApiError::not_found("User not found"))?,
    ))
}

#[derive(Deserialize)]
pub struct KeyLabel {
    name: String,
}

pub async fn rename_api_key(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<KeyLabel>,
) -> ApiResult<ApiKeyRecord> {
    let key = state
        .db
        .rename_api_key(&id, &body.name)
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?
        .ok_or_else(|| ApiError::not_found("API key not found"))?;
    Ok(Json(key))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ResetUserPasswordPayload {
    pub password: Option<String>,
    pub require_change: Option<bool>,
}

pub async fn reset_user_password(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    body: Option<Json<ResetUserPasswordPayload>>,
) -> ApiResult<ResetUserPasswordResponse> {
    let payload = body.map(|Json(v)| v).unwrap_or_default();
    let temp_password = match payload
        .password
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        Some(custom) => {
            validate_password(custom).map_err(ApiError::bad_request)?;
            custom.to_string()
        }
        None => generate_temporary_password(),
    };
    let require_change = payload.require_change.unwrap_or(true);
    let hash = hash_password(temp_password.clone()).await?;
    let user = state
        .db
        .reset_user_password(&id, &hash, require_change)
        .await
        .map_err(ApiError::conflict)?
        .ok_or_else(|| ApiError::not_found("User not found"))?;
    Ok(Json(ResetUserPasswordResponse {
        user,
        temporary_password: temp_password,
        must_change_password: require_change,
    }))
}

pub async fn me_login_methods(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<UserLoginMethodsView> {
    let identity = resolve_request_identity(&state, &headers)
        .await?
        .ok_or_else(|| ApiError(StatusCode::UNAUTHORIZED, "Authentication required".into()))?;
    let user = identity
        .user
        .ok_or_else(|| ApiError::bad_request("Sign-in methods require a user session"))?;
    let view = state
        .db
        .detailed_login_methods(&user.id)
        .await?
        .ok_or_else(|| ApiError::not_found("User not found"))?;
    Ok(Json(view))
}

pub async fn disable_own_password_login(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<UserLoginMethodsView> {
    let identity = resolve_request_identity(&state, &headers)
        .await?
        .ok_or_else(|| ApiError(StatusCode::UNAUTHORIZED, "Authentication required".into()))?;
    let user = identity
        .user
        .ok_or_else(|| ApiError::bad_request("Disabling local password requires a user session"))?;
    state
        .db
        .disable_user_password_login(&user.id)
        .await
        .map_err(ApiError::conflict)?;
    let view = state
        .db
        .detailed_login_methods(&user.id)
        .await?
        .ok_or_else(|| ApiError::not_found("User not found"))?;
    Ok(Json(view))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnablePasswordLoginPayload {
    pub new_password: String,
}

pub async fn enable_own_password_login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<EnablePasswordLoginPayload>,
) -> ApiResult<UserLoginMethodsView> {
    validate_password(&body.new_password).map_err(ApiError::bad_request)?;
    let identity = resolve_request_identity(&state, &headers)
        .await?
        .ok_or_else(|| ApiError(StatusCode::UNAUTHORIZED, "Authentication required".into()))?;
    let user = identity
        .user
        .ok_or_else(|| ApiError::bad_request("Enabling local password requires a user session"))?;
    if user.sso_only {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "This account is restricted to SSO-only sign-in by an administrator".into(),
        ));
    }
    let hash = hash_password(body.new_password).await?;
    state
        .db
        .enable_user_password_login(&user.id, &hash, false)
        .await
        .map_err(|e| ApiError(StatusCode::FORBIDDEN, e.to_string()))?;
    let view = state
        .db
        .detailed_login_methods(&user.id)
        .await?
        .ok_or_else(|| ApiError::not_found("User not found"))?;
    Ok(Json(view))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct UpdateUserLoginMethodsPayload {
    pub password_login_enabled: Option<bool>,
    pub new_password: Option<String>,
    pub sso_only: Option<bool>,
    #[serde(default)]
    pub assign_providers: Vec<SsoAssignmentInput>,
    #[serde(default)]
    pub remove_providers: Vec<String>,
}

pub async fn update_user_login_methods(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<UpdateUserLoginMethodsPayload>,
) -> ApiResult<UserLoginMethodsView> {
    let new_hash = match body.new_password.as_deref().filter(|s| !s.is_empty()) {
        Some(pw) => {
            validate_password(pw).map_err(ApiError::bad_request)?;
            Some(hash_password(pw.to_string()).await?)
        }
        None => None,
    };
    let assigns: Vec<(String, String)> = body
        .assign_providers
        .into_iter()
        .map(|a| (a.provider_id, a.email))
        .collect();
    let updated = state
        .db
        .update_user_login_methods_admin(
            &id,
            body.password_login_enabled,
            new_hash.as_deref(),
            body.sso_only,
            &assigns,
            &body.remove_providers,
        )
        .await
        .map_err(ApiError::conflict)?
        .ok_or_else(|| ApiError::not_found("User not found"))?;
    Ok(Json(updated))
}

pub async fn admin_unlink_user_sso(
    State(state): State<AppState>,
    AxumPath((id, provider)): AxumPath<(String, String)>,
) -> ApiResult<UserLoginMethodsView> {
    let removed = state
        .db
        .unlink_sso_identity(&id, &provider)
        .await
        .map_err(ApiError::conflict)?;
    if !removed {
        return Err(ApiError::not_found(
            "Linked SSO provider not found on this user",
        ));
    }
    let view = state
        .db
        .detailed_login_methods(&id)
        .await?
        .ok_or_else(|| ApiError::not_found("User not found"))?;
    Ok(Json(view))
}
