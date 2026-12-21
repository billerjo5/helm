use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use argon2::password_hash::rand_core::OsRng;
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
    UserRecord, UserRole,
};
use helm_db::hash_secret_token;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::Semaphore;

use crate::{ApiError, ApiResult, AppState};

pub const SESSION_COOKIE_NAME: &str = "helm_session";
pub(crate) const SESSION_TTL_DAYS: i64 = 7;
const MAX_CONCURRENT_ARGON2: usize = 4;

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
            if trimmed.starts_with("hlm_key_") {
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

pub(crate) fn build_session_cookie(token: &str, max_age_secs: i64, secure: bool) -> HeaderValue {
    let mut s = format!(
        "{SESSION_COOKIE_NAME}={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age={max_age_secs}"
    );
    if secure {
        s.push_str("; Secure");
    }
    HeaderValue::from_str(&s).unwrap_or_else(|_| {
        HeaderValue::from_static("helm_session=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0")
    })
}

fn role_to_scope(role: UserRole) -> ApiKeyScope {
    match role {
        UserRole::Admin => ApiKeyScope::Admin,
        UserRole::Operator => ApiKeyScope::Write,
        UserRole::Viewer => ApiKeyScope::Read,
    }
}

fn is_public_api_path(path: &str) -> bool {
    matches!(
        path,
        "/auth/status"
            | "/auth/setup"
            | "/auth/login"
            | "/auth/logout"
            | "/auth/oidc/login"
            | "/auth/oidc/callback"
            | "/nodes/ws"
            | "/api/v1/auth/status"
            | "/api/v1/auth/setup"
            | "/api/v1/auth/login"
            | "/api/v1/auth/logout"
            | "/api/v1/auth/oidc/login"
            | "/api/v1/auth/oidc/callback"
            | "/api/v1/nodes/ws"
    ) || path.starts_with("/relay/jobs/")
        || path.starts_with("/api/v1/relay/jobs/")
}

fn is_admin_only_path(path: &str, method: &Method) -> bool {
    let p = path.strip_prefix("/api/v1").unwrap_or(path);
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
    {
        return true;
    }
    // Every database backup endpoint (create, list, download, delete, restore) is strictly admin-only
    // because backups contain password hashes, API key hashes, and integration credentials.
    if p == "/system/cache" || p == "/system/backup" || p == "/system/backups" || p.starts_with("/system/backups/") {
        return true;
    }
    if p == "/stats/space-saved" && *method == Method::POST {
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
    if p.starts_with("/integrations") && *method != Method::GET {
        return true;
    }
    false
}

fn scope_permits(scope: ApiKeyScope, method: &Method, path: &str) -> bool {
    let p = path.strip_prefix("/api/v1").unwrap_or(path);
    match scope {
        ApiKeyScope::Admin => true,
        ApiKeyScope::Write => !is_admin_only_path(p, method),
        ApiKeyScope::Read => {
            if *method != Method::GET && *method != Method::HEAD {
                return false;
            }
            // Read-scoped keys cannot read admin-only user/api-key/OIDC config listings or download raw DB backups
            !is_admin_only_path(p, method)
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
            }));
        }
        return Ok(None);
    }
    if let Some(sess_tok) = extract_cookie(headers, SESSION_COOKIE_NAME) {
        if let Some(user) = state.db.validate_session(&sess_tok).await? {
            return Ok(Some(AuthIdentity {
                scope: role_to_scope(user.role),
                user: Some(user),
                via_cookie: true,
                session_token_hash: Some(hash_secret_token(&sess_tok)),
            }));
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
    let path = req.uri().path().to_string();
    let method = req.method().clone();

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
        return next.run(req).await;
    }

    let identity = match resolve_request_identity(&state, req.headers()).await {
        Ok(Some(id)) => id,
        Ok(None) => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "Authentication required" })),
            )
                .into_response();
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

    // Allow authenticated users to change their own password regardless of role
    let norm_path = path.strip_prefix("/api/v1").unwrap_or(&path);
    let permitted = if norm_path == "/auth/change-password" && identity.user.is_some() {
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

pub async fn get_auth_status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<AuthStatusResponse> {
    let has_users = state.db.count_users().await? > 0;
    let auth_enabled = state.db.is_auth_enabled().await?;
    let identity = resolve_request_identity(&state, &headers).await?;
    let oidc_cfg = state.db.get_oidc_config().await.unwrap_or_default();
    let oidc_enabled = oidc_cfg.enabled
        && !oidc_cfg.issuer_url.trim().is_empty()
        && !oidc_cfg.client_id.trim().is_empty();
    Ok(Json(AuthStatusResponse {
        auth_enabled,
        has_users,
        authenticated: !auth_enabled || identity.is_some(),
        user: identity.and_then(|i| i.user),
        oidc_enabled,
        oidc_provider_name: if oidc_enabled {
            Some(oidc_cfg.provider_name)
        } else {
            None
        },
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
    let cookie = build_session_cookie(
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
    let cookie = build_session_cookie(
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
    if let Some(tok) = extract_cookie(&headers, SESSION_COOKIE_NAME) {
        let _ = state.db.delete_session_by_token(&tok).await;
    }
    let cookie = build_session_cookie("", 0, is_https_request(&headers));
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateUserPayload {
    pub username: String,
    pub password: String,
    #[serde(default = "default_operator_role")]
    pub role: UserRole,
}

fn default_operator_role() -> UserRole {
    UserRole::Operator
}

pub async fn create_user(
    State(state): State<AppState>,
    Json(body): Json<CreateUserPayload>,
) -> ApiResult<UserRecord> {
    let username = validate_username(&body.username).map_err(ApiError::bad_request)?;
    validate_password(&body.password).map_err(ApiError::bad_request)?;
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
    let hash = hash_password(body.password).await?;
    let user = state.db.create_user(&username, &hash, body.role).await?;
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
    let ok = state.db.delete_api_key(&id).await?;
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
