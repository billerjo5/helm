use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use argon2::password_hash::rand_core::{OsRng, RngCore};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::header::{ACCEPT, AUTHORIZATION, HOST, LOCATION, SET_COOKIE, USER_AGENT};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use helm_core::{
    GoogleOAuthImportResponse, OidcConfigView, OidcStoredConfig, PublicSsoProvider,
    SsoProviderKind, SsoProviderStoredConfig, SsoProviderView, UpdateOidcConfigRequest,
    UpdateSsoProviderRequest, UserLoginMethodsView, UserRole,
};
use jsonwebtoken::jwk::{Jwk, JwkSet};
use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use url::Url;

use crate::auth::{
    build_signed_session_cookie, extract_cookie, is_https_request, resolve_request_identity,
    SESSION_TTL_DAYS,
};
use crate::{ApiError, ApiResult, AppState};

const OIDC_STATE_COOKIE_NAME: &str = "helm_oidc_state";
const OIDC_STATE_TTL: Duration = Duration::from_secs(600);
const MAX_PENDING_OIDC_STATES: usize = 256;

#[derive(Debug, Clone)]
pub struct PendingOidcAuth {
    pub provider_id: String,
    pub nonce: String,
    pub code_verifier: String,
    pub redirect_uri: String,
    pub issuer: String,
    pub link_user_id: Option<String>,
    pub created_at: Instant,
}

#[derive(Clone, Default)]
pub struct OidcStateStore {
    pending: Arc<Mutex<HashMap<String, PendingOidcAuth>>>,
}

impl OidcStateStore {
    pub fn insert(&self, state: String, entry: PendingOidcAuth) -> Result<()> {
        let mut map = self
            .pending
            .lock()
            .map_err(|_| anyhow!("OIDC state store poisoned"))?;
        let now = Instant::now();
        map.retain(|_, v| now.duration_since(v.created_at) < OIDC_STATE_TTL);
        if map.len() >= MAX_PENDING_OIDC_STATES {
            return Err(anyhow!(
                "Too many concurrent SSO login attempts; try again shortly"
            ));
        }
        map.insert(state, entry);
        Ok(())
    }

    pub fn take(&self, state: &str) -> Option<PendingOidcAuth> {
        let mut map = self.pending.lock().ok()?;
        let now = Instant::now();
        map.retain(|_, v| now.duration_since(v.created_at) < OIDC_STATE_TTL);
        let entry = map.remove(state)?;
        if now.duration_since(entry.created_at) < OIDC_STATE_TTL {
            Some(entry)
        } else {
            None
        }
    }
}

#[derive(Debug, Deserialize)]
struct OidcDiscoveryDoc {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
    #[serde(default)]
    token_endpoint_auth_methods_supported: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct OidcTokenResponse {
    id_token: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GithubTokenResponse {
    access_token: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GithubUserProfile {
    id: i64,
    login: String,
    name: Option<String>,
    email: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GithubEmailEntry {
    email: String,
    primary: bool,
    verified: bool,
}

#[derive(Debug, Deserialize)]
pub struct OidcCallbackQuery {
    pub code: Option<String>,
    pub state: Option<String>,
    pub error: Option<String>,
    pub error_description: Option<String>,
}

fn random_urlsafe_token(num_bytes: usize) -> String {
    let mut bytes = vec![0u8; num_bytes];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn pkce_challenge_s256(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

fn ct_eq(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

fn normalize_issuer(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_string()
}

fn is_loopback_host(host: &str) -> bool {
    matches!(
        host.trim().to_ascii_lowercase().as_str(),
        "localhost" | "127.0.0.1" | "::1" | "[::1]"
    )
}

pub fn validate_provider_id(raw: &str) -> Result<String, String> {
    let id = raw.trim().to_ascii_lowercase();
    if id.len() < 2 || id.len() > 32 {
        return Err("Provider ID must be between 2 and 32 characters".into());
    }
    if matches!(id.as_str(), "providers" | "public" | "config") {
        return Err(format!("Provider ID '{id}' is reserved"));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
        || !id.as_bytes()[0].is_ascii_alphanumeric()
    {
        return Err("Provider ID may only contain lowercase letters, digits, '-' and '_'".into());
    }
    Ok(id)
}

fn validate_oidc_url(raw: &str, field: &str) -> Result<Url, String> {
    let trimmed = raw.trim();
    let parsed = Url::parse(trimmed).map_err(|_| format!("{field} must be a valid URL"))?;
    let Some(host) = parsed.host_str() else {
        return Err(format!("{field} must include a valid host"));
    };
    match parsed.scheme() {
        "https" => Ok(parsed),
        "http" if is_loopback_host(host) => Ok(parsed),
        "http" => Err(format!(
            "{field} must use https:// (plain http:// is permitted only for loopback hosts)"
        )),
        _ => Err(format!("{field} must use https://")),
    }
}

fn build_oidc_state_cookie(base: &str, value: &str, max_age_secs: i64, secure: bool) -> HeaderValue {
    // Path=/api/v1/auth covers both legacy /api/v1/auth/oidc/callback and /api/v1/auth/sso/{provider}/callback.
    let mut s = format!(
        "{OIDC_STATE_COOKIE_NAME}={value}; HttpOnly; SameSite=Lax; Path={base}/api/v1/auth; Max-Age={max_age_secs}"
    );
    if secure {
        s.push_str("; Secure");
    }
    HeaderValue::from_str(&s).unwrap_or_else(|_| {
        HeaderValue::from_static(
            "helm_oidc_state=; HttpOnly; SameSite=Lax; Path=/api/v1/auth; Max-Age=0",
        )
    })
}

fn redirect_with_error(base: &str, msg: &str, secure: bool) -> Response {
    let mut url = Url::parse("http://helm.local/").expect("static base url");
    url.query_pairs_mut().append_pair("oidc_error", msg);
    let loc = format!("{base}/?{}", url.query().unwrap_or(""));
    let mut resp = (
        StatusCode::FOUND,
        [(
            LOCATION,
            HeaderValue::from_str(&loc).unwrap_or_else(|_| HeaderValue::from_static("/")),
        )],
    )
        .into_response();
    resp.headers_mut()
        .append(SET_COOKIE, build_oidc_state_cookie(base, "", 0, secure));
    resp
}

fn redirect_with_linked(base: &str, provider_id: &str, secure: bool) -> Response {
    let mut url = Url::parse("http://helm.local/").expect("static base url");
    url.query_pairs_mut().append_pair("sso_linked", provider_id);
    let loc = format!("{base}/?{}", url.query().unwrap_or(""));
    let mut resp = (
        StatusCode::FOUND,
        [(
            LOCATION,
            HeaderValue::from_str(&loc).unwrap_or_else(|_| HeaderValue::from_static("/")),
        )],
    )
        .into_response();
    resp.headers_mut()
        .append(SET_COOKIE, build_oidc_state_cookie(base, "", 0, secure));
    resp
}

fn resolve_provider_redirect_uri(
    base: &str,
    cfg: &SsoProviderStoredConfig,
    headers: &HeaderMap,
    legacy_oidc_route: bool,
) -> Result<String> {
    let configured = cfg.redirect_uri.trim();
    if !configured.is_empty() {
        validate_oidc_url(configured, "redirectUri").map_err(|e| anyhow!(e))?;
        return Ok(configured.to_string());
    }
    let host = headers
        .get(HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("SSO redirectUri is not configured and Host header is missing"))?;
    let scheme = if is_https_request(headers) {
        "https"
    } else {
        "http"
    };
    let derived = if legacy_oidc_route {
        format!("{scheme}://{host}{base}/api/v1/auth/oidc/callback")
    } else {
        format!("{scheme}://{host}{base}/api/v1/auth/sso/{}/callback", cfg.id)
    };
    validate_oidc_url(&derived, "redirectUri").map_err(|e| anyhow!(e))?;
    Ok(derived)
}

fn oidc_http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| anyhow!("Failed to initialize HTTP client: {e}"))
}

fn is_entra_multitenant(cfg: &SsoProviderStoredConfig) -> bool {
    if cfg.kind != SsoProviderKind::Entra {
        return false;
    }
    let tenant = cfg.tenant_id.trim().to_ascii_lowercase();
    tenant.is_empty() || matches!(tenant.as_str(), "common" | "organizations" | "consumers")
}

async fn fetch_discovery(
    client: &reqwest::Client,
    issuer_url: &str,
    allow_tenant_template: bool,
) -> Result<OidcDiscoveryDoc> {
    let base = normalize_issuer(issuer_url);
    let well_known = format!("{base}/.well-known/openid-configuration");
    let resp = client
        .get(&well_known)
        .send()
        .await
        .map_err(|e| anyhow!("Failed to fetch OIDC discovery document: {e}"))?;
    if !resp.status().is_success() {
        return Err(anyhow!(
            "OIDC discovery endpoint returned HTTP {}",
            resp.status().as_u16()
        ));
    }
    let doc: OidcDiscoveryDoc = resp
        .json()
        .await
        .map_err(|e| anyhow!("Invalid OIDC discovery JSON: {e}"))?;
    let norm_doc_issuer = normalize_issuer(&doc.issuer);
    let issuer_ok = norm_doc_issuer == base
        || (allow_tenant_template && norm_doc_issuer.contains("{tenantid}"));
    if !issuer_ok {
        return Err(anyhow!(
            "OIDC discovery issuer '{}' does not match configured issuerUrl '{}'",
            doc.issuer,
            base
        ));
    }
    validate_oidc_url(&doc.authorization_endpoint, "authorization_endpoint")
        .map_err(|e| anyhow!(e))?;
    validate_oidc_url(&doc.token_endpoint, "token_endpoint").map_err(|e| anyhow!(e))?;
    validate_oidc_url(&doc.jwks_uri, "jwks_uri").map_err(|e| anyhow!(e))?;
    Ok(doc)
}

fn is_allowed_asymmetric_alg(alg: Algorithm) -> bool {
    matches!(
        alg,
        Algorithm::RS256
            | Algorithm::RS384
            | Algorithm::RS512
            | Algorithm::ES256
            | Algorithm::ES384
            | Algorithm::PS256
            | Algorithm::PS384
            | Algorithm::PS512
            | Algorithm::EdDSA
    )
}

fn select_jwk<'a>(jwks: &'a JwkSet, kid: Option<&str>) -> Option<&'a Jwk> {
    if let Some(k) = kid {
        jwks.find(k)
    } else if jwks.keys.len() == 1 {
        jwks.keys.first()
    } else {
        None
    }
}

fn extract_claim_groups(claims: &serde_json::Value, claim_name: &str) -> Vec<String> {
    let key = claim_name.trim();
    if key.is_empty() {
        return Vec::new();
    }
    let Some(val) = claims.get(key) else {
        return Vec::new();
    };
    match val {
        serde_json::Value::Array(items) => items
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
            .filter(|s| !s.is_empty())
            .collect(),
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Vec::new()
            } else {
                vec![trimmed.to_string()]
            }
        }
        _ => Vec::new(),
    }
}

pub fn map_oidc_role(cfg: &OidcStoredConfig, claims: &serde_json::Value) -> UserRole {
    let groups = extract_claim_groups(claims, &cfg.role_claim);
    if groups.iter().any(|g| {
        cfg.admin_groups
            .iter()
            .any(|ag| !ag.trim().is_empty() && ag.trim().eq_ignore_ascii_case(g))
    }) {
        return UserRole::Admin;
    }
    if groups.iter().any(|g| {
        cfg.operator_groups
            .iter()
            .any(|og| !og.trim().is_empty() && og.trim().eq_ignore_ascii_case(g))
    }) {
        return UserRole::Operator;
    }
    cfg.default_role
}

fn map_provider_role(cfg: &SsoProviderStoredConfig, claims: &serde_json::Value) -> UserRole {
    map_oidc_role(&cfg.to_legacy_oidc(), claims)
}

fn verified_email(claims: &serde_json::Value) -> bool {
    claims
        .get("email")
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.trim().is_empty())
        && claims.get("email_verified").and_then(|v| v.as_bool()) == Some(true)
}

#[test]
fn verified_email_requires_boolean_claim_and_address() {
    use serde_json::json;
    for claims in [
        json!({}),
        json!({"email":"test"}),
        json!({"email":"test","email_verified":"true"}),
        json!({"email_verified":true,"email":" "}),
        json!({"email":"test","email_verified":false}),
    ] {
        assert!(!verified_email(&claims));
    }
    assert!(verified_email(
        &json!({"email":"person@example.test","email_verified":true})
    ));
}

// ─── Environment-Managed SSO Provider Loading ────────────────────────────────

fn env_var_nonempty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn env_bool(name: &str, default: bool) -> bool {
    match env_var_nonempty(name).as_deref().map(str::to_ascii_lowercase).as_deref() {
        Some("true" | "1" | "yes" | "on") => true,
        Some("false" | "0" | "no" | "off") => false,
        _ => default,
    }
}

fn env_csv(name: &str) -> Vec<String> {
    env_var_nonempty(name)
        .map(|s| {
            s.split(',')
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Load environment-managed SSO providers (`HELM_SSO_GOOGLE_*`, `HELM_SSO_ENTRA_*`,
/// `HELM_SSO_GITHUB_*`, `HELM_SSO_OIDC_*`). Secrets are never logged.
pub fn load_env_sso_providers() -> BTreeMap<String, SsoProviderStoredConfig> {
    let mut map = BTreeMap::new();
    for (id, kind, prefix) in [
        ("google", SsoProviderKind::Google, "HELM_SSO_GOOGLE"),
        ("entra", SsoProviderKind::Entra, "HELM_SSO_ENTRA"),
        ("github", SsoProviderKind::Github, "HELM_SSO_GITHUB"),
        ("oidc", SsoProviderKind::Oidc, "HELM_SSO_OIDC"),
    ] {
        let Some(client_id) = env_var_nonempty(&format!("{prefix}_CLIENT_ID")) else {
            continue;
        };
        let mut cfg = SsoProviderStoredConfig::default_for(id, kind);
        cfg.enabled = env_bool(&format!("{prefix}_ENABLED"), true);
        cfg.allow_new_signins = env_bool(&format!("{prefix}_ALLOW_NEW_SIGNINS"), true);
        cfg.client_id = client_id;
        if let Some(sec) = env_var_nonempty(&format!("{prefix}_CLIENT_SECRET")) {
            cfg.client_secret = sec;
        }
        if let Some(name) = env_var_nonempty(&format!("{prefix}_NAME"))
            .or_else(|| env_var_nonempty(&format!("{prefix}_PROVIDER_NAME")))
        {
            cfg.display_name = name;
        }
        if let Some(issuer) = env_var_nonempty(&format!("{prefix}_ISSUER_URL")) {
            cfg.issuer_url = normalize_issuer(&issuer);
        }
        if let Some(tenant) = env_var_nonempty(&format!("{prefix}_TENANT_ID"))
            .or_else(|| env_var_nonempty(&format!("{prefix}_TENANT")))
        {
            cfg.tenant_id = tenant;
        }
        if let Some(api_base) = env_var_nonempty(&format!("{prefix}_API_BASE_URL")) {
            cfg.api_base_url = normalize_issuer(&api_base);
        }
        if let Some(redir) = env_var_nonempty(&format!("{prefix}_REDIRECT_URI")) {
            cfg.redirect_uri = redir;
        }
        if let Some(scopes) = env_var_nonempty(&format!("{prefix}_SCOPES")) {
            cfg.scopes = scopes;
        }
        if let Some(claim) = env_var_nonempty(&format!("{prefix}_ROLE_CLAIM")) {
            cfg.role_claim = claim;
        }
        let admin_groups = env_csv(&format!("{prefix}_ADMIN_GROUPS"));
        if !admin_groups.is_empty() {
            cfg.admin_groups = admin_groups;
        }
        let operator_groups = env_csv(&format!("{prefix}_OPERATOR_GROUPS"));
        if !operator_groups.is_empty() {
            cfg.operator_groups = operator_groups;
        }
        if let Some(role) = env_var_nonempty(&format!("{prefix}_DEFAULT_ROLE")) {
            cfg.default_role = UserRole::from_str_lossy(&role);
        }
        cfg.auto_provision_users = env_bool(&format!("{prefix}_AUTO_PROVISION"), cfg.auto_provision_users);
        cfg.sync_role_on_login = env_bool(&format!("{prefix}_SYNC_ROLE"), cfg.sync_role_on_login);
        cfg.require_verified_email =
            env_bool(&format!("{prefix}_REQUIRE_VERIFIED_EMAIL"), cfg.require_verified_email);
        map.insert(id.to_string(), cfg);
    }
    map
}

pub async fn effective_sso_providers(
    state: &AppState,
) -> Result<Vec<(SsoProviderStoredConfig, bool)>> {
    let mut stored = state.db.get_sso_providers_stored().await?;
    let mut env_ids = std::collections::HashSet::new();
    for (id, env_cfg) in state.auth_runtime.env_sso_providers.iter() {
        stored.insert(id.clone(), env_cfg.clone());
        env_ids.insert(id.clone());
    }
    // Stable presentation order: google, entra, github, oidc, then custom slugs alphabetically.
    let priority = |id: &str| match id {
        "google" => 0,
        "entra" => 1,
        "github" => 2,
        "oidc" => 3,
        _ => 4,
    };
    let mut list: Vec<(SsoProviderStoredConfig, bool)> = stored
        .into_iter()
        .map(|(id, cfg)| {
            let env_managed = env_ids.contains(&id);
            (cfg, env_managed)
        })
        .collect();
    list.sort_by(|(a, _), (b, _)| {
        priority(&a.id)
            .cmp(&priority(&b.id))
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(list)
}

pub async fn effective_sso_provider(
    state: &AppState,
    id: &str,
) -> Result<Option<(SsoProviderStoredConfig, bool)>> {
    let norm = id.trim().to_ascii_lowercase();
    if let Some(env_cfg) = state.auth_runtime.env_sso_providers.get(&norm) {
        return Ok(Some((env_cfg.clone(), true)));
    }
    let stored = state.db.get_sso_providers_stored().await?;
    Ok(stored.get(&norm).cloned().map(|c| (c, false)))
}

pub fn public_sso_providers_from(
    providers: &[(SsoProviderStoredConfig, bool)],
) -> Vec<PublicSsoProvider> {
    providers
        .iter()
        .filter(|(p, _)| p.enabled && p.allow_new_signins && p.is_configured())
        .map(|(p, _)| PublicSsoProvider {
            id: p.id.clone(),
            kind: p.kind.as_str().to_string(),
            name: if p.display_name.trim().is_empty() {
                p.id.clone()
            } else {
                p.display_name.clone()
            },
            login_url: if p.id == "oidc" {
                "/api/v1/auth/oidc/login".to_string()
            } else {
                format!("/api/v1/auth/sso/{}/login", p.id)
            },
        })
        .collect()
}

// ─── Legacy Single-OIDC HTTP Handlers (100% Backwards Compatible) ───────────

pub async fn get_oidc_config(State(state): State<AppState>) -> ApiResult<OidcConfigView> {
    let (cfg, env_managed) = effective_sso_provider(&state, "oidc")
        .await?
        .unwrap_or_else(|| {
            (
                SsoProviderStoredConfig::default_for("oidc", SsoProviderKind::Oidc),
                false,
            )
        });
    let mut view = cfg.to_legacy_oidc().to_view();
    view.allow_new_signins = cfg.allow_new_signins;
    view.env_managed = env_managed;
    Ok(Json(view))
}

pub async fn update_oidc_config(
    State(state): State<AppState>,
    Json(req): Json<UpdateOidcConfigRequest>,
) -> ApiResult<OidcConfigView> {
    if state.auth_runtime.env_sso_providers.contains_key("oidc") {
        return Err(ApiError::conflict(
            "OIDC provider is managed via environment variables and cannot be edited",
        ));
    }
    let existing_provider = effective_sso_provider(&state, "oidc")
        .await?
        .map(|(c, _)| c)
        .unwrap_or_else(|| SsoProviderStoredConfig::default_for("oidc", SsoProviderKind::Oidc));
    let existing = existing_provider.to_legacy_oidc();
    let issuer = normalize_issuer(&req.issuer_url);
    let client_id = req.client_id.trim().to_string();
    let redirect_uri = req.redirect_uri.trim().to_string();
    let provider_name = if req.provider_name.trim().is_empty() {
        "SSO".to_string()
    } else {
        req.provider_name.trim().chars().take(48).collect()
    };
    let scopes = if req.scopes.trim().is_empty() {
        "openid email profile".to_string()
    } else {
        let s = req.scopes.trim().to_string();
        if !s.split_whitespace().any(|t| t == "openid") {
            return Err(ApiError::bad_request(
                "OIDC scopes must include 'openid'",
            ));
        }
        s
    };

    if req.enabled {
        validate_oidc_url(&issuer, "issuerUrl").map_err(ApiError::bad_request)?;
        if client_id.is_empty() {
            return Err(ApiError::bad_request(
                "clientId is required when OIDC is enabled",
            ));
        }
        if !redirect_uri.is_empty() {
            validate_oidc_url(&redirect_uri, "redirectUri").map_err(ApiError::bad_request)?;
        }
    } else if !issuer.is_empty() {
        validate_oidc_url(&issuer, "issuerUrl").map_err(ApiError::bad_request)?;
    }

    let endpoint_changed =
        normalize_issuer(&existing.issuer_url) != issuer || existing.client_id.trim() != client_id;

    let client_secret = if req.clear_client_secret {
        String::new()
    } else if let Some(raw) = req.client_secret.as_deref() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            if endpoint_changed {
                String::new()
            } else {
                existing.client_secret.clone()
            }
        } else {
            trimmed.to_string()
        }
    } else if endpoint_changed {
        String::new()
    } else {
        existing.client_secret.clone()
    };

    let clean_groups = |v: Vec<String>| -> Vec<String> {
        v.into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    };

    let stored = OidcStoredConfig {
        enabled: req.enabled,
        provider_name,
        issuer_url: issuer,
        client_id,
        client_secret,
        redirect_uri,
        scopes,
        role_claim: if req.role_claim.trim().is_empty() {
            "groups".to_string()
        } else {
            req.role_claim.trim().to_string()
        },
        admin_groups: clean_groups(req.admin_groups),
        operator_groups: clean_groups(req.operator_groups),
        default_role: req.default_role,
        auto_provision_users: req.auto_provision_users,
        sync_role_on_login: req.sync_role_on_login,
        require_verified_email: req
            .require_verified_email
            .unwrap_or(existing.require_verified_email),
    };

    let mut provider_cfg = SsoProviderStoredConfig::from_legacy_oidc(&stored);
    provider_cfg.allow_new_signins = req
        .allow_new_signins
        .unwrap_or(existing_provider.allow_new_signins);
    state.db.set_sso_provider_stored(&provider_cfg).await?;

    let mut view = stored.to_view();
    view.allow_new_signins = provider_cfg.allow_new_signins;
    view.env_managed = false;
    Ok(Json(view))
}

pub async fn oidc_login(State(state): State<AppState>, headers: HeaderMap) -> Response {
    start_sso_browser_flow(&state, "oidc", &headers, None, true).await
}

pub async fn oidc_callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<OidcCallbackQuery>,
) -> Response {
    handle_sso_callback(&state, "oidc", &headers, q).await
}

// ─── Multi-Provider Admin & Public Handlers ──────────────────────────────────

pub async fn list_sso_providers(State(state): State<AppState>) -> ApiResult<Vec<SsoProviderView>> {
    let providers = effective_sso_providers(&state).await?;
    Ok(Json(
        providers
            .into_iter()
            .map(|(cfg, env_managed)| cfg.to_view(env_managed))
            .collect(),
    ))
}

pub async fn list_public_sso_providers(
    State(state): State<AppState>,
) -> ApiResult<Vec<PublicSsoProvider>> {
    let providers = effective_sso_providers(&state).await?;
    Ok(Json(public_sso_providers_from(&providers)))
}

pub async fn update_sso_provider(
    State(state): State<AppState>,
    AxumPath(raw_provider): AxumPath<String>,
    Json(req): Json<UpdateSsoProviderRequest>,
) -> ApiResult<SsoProviderView> {
    let id = validate_provider_id(&raw_provider).map_err(ApiError::bad_request)?;
    if state.auth_runtime.env_sso_providers.contains_key(&id) {
        return Err(ApiError::conflict(format!(
            "SSO provider '{id}' is managed via environment variables and cannot be edited"
        )));
    }
    let existing = state
        .db
        .get_sso_providers_stored()
        .await?
        .get(&id)
        .cloned()
        .unwrap_or_else(|| {
            let kind = req
                .kind
                .unwrap_or_else(|| SsoProviderKind::from_id_or_str(&id));
            SsoProviderStoredConfig::default_for(&id, kind)
        });

    let kind = match id.as_str() {
        "google" => SsoProviderKind::Google,
        "entra" => SsoProviderKind::Entra,
        "github" => SsoProviderKind::Github,
        "oidc" => SsoProviderKind::Oidc,
        _ => req.kind.unwrap_or(existing.kind),
    };

    let enabled = req.enabled.unwrap_or(existing.enabled);
    let allow_new_signins = req.allow_new_signins.unwrap_or(existing.allow_new_signins);
    let display_name = match req.display_name {
        Some(v) if !v.trim().is_empty() => v.trim().chars().take(48).collect(),
        Some(_) => existing.display_name.clone(),
        None => existing.display_name.clone(),
    };
    let issuer_url = match req.issuer_url {
        Some(v) => normalize_issuer(&v),
        None => existing.issuer_url.clone(),
    };
    let tenant_id = match req.tenant_id {
        Some(v) => v.trim().to_string(),
        None => existing.tenant_id.clone(),
    };
    let api_base_url = match req.api_base_url {
        Some(v) => normalize_issuer(&v),
        None => existing.api_base_url.clone(),
    };
    let client_id = match req.client_id {
        Some(v) => v.trim().to_string(),
        None => existing.client_id.clone(),
    };
    let redirect_uri = match req.redirect_uri {
        Some(v) => v.trim().to_string(),
        None => existing.redirect_uri.clone(),
    };
    let scopes = match req.scopes {
        Some(v) if !v.trim().is_empty() => {
            let s = v.trim().to_string();
            if kind != SsoProviderKind::Github && !s.split_whitespace().any(|t| t == "openid") {
                return Err(ApiError::bad_request(
                    "OIDC provider scopes must include 'openid'",
                ));
            }
            s
        }
        _ => existing.scopes.clone(),
    };

    if kind == SsoProviderKind::Entra && !tenant_id.is_empty() {
        let valid_tenant = tenant_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'));
        if !valid_tenant {
            return Err(ApiError::bad_request(
                "Entra tenantId may only contain letters, digits, '-', '.' and '_'",
            ));
        }
    }

    let mut candidate = existing.clone();
    candidate.id = id.clone();
    candidate.kind = kind;
    candidate.enabled = enabled;
    candidate.allow_new_signins = allow_new_signins;
    candidate.display_name = display_name;
    candidate.issuer_url = issuer_url.clone();
    candidate.tenant_id = tenant_id.clone();
    candidate.api_base_url = api_base_url.clone();
    candidate.client_id = client_id.clone();
    candidate.redirect_uri = redirect_uri.clone();
    candidate.scopes = scopes;

    let endpoint_changed = existing.effective_issuer_url() != candidate.effective_issuer_url()
        || existing.client_id.trim() != client_id;

    let client_secret = if req.clear_client_secret {
        String::new()
    } else if let Some(raw) = req.client_secret.as_deref() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            if endpoint_changed {
                String::new()
            } else {
                existing.client_secret.clone()
            }
        } else {
            trimmed.to_string()
        }
    } else if endpoint_changed {
        String::new()
    } else {
        existing.client_secret.clone()
    };
    candidate.client_secret = client_secret;

    if !candidate.issuer_url.is_empty() {
        validate_oidc_url(&candidate.issuer_url, "issuerUrl").map_err(ApiError::bad_request)?;
    }
    if !candidate.api_base_url.is_empty() {
        validate_oidc_url(&candidate.api_base_url, "apiBaseUrl").map_err(ApiError::bad_request)?;
    }
    if !candidate.redirect_uri.is_empty() {
        validate_oidc_url(&candidate.redirect_uri, "redirectUri").map_err(ApiError::bad_request)?;
    }
    if candidate.enabled {
        let eff_issuer = candidate.effective_issuer_url();
        validate_oidc_url(&eff_issuer, "issuerUrl").map_err(ApiError::bad_request)?;
        if candidate.client_id.is_empty() {
            return Err(ApiError::bad_request(
                "clientId is required when provider is enabled",
            ));
        }
        if kind == SsoProviderKind::Github && candidate.client_secret.is_empty() {
            return Err(ApiError::bad_request(
                "clientSecret is required when GitHub OAuth is enabled",
            ));
        }
    }

    let clean_groups = |v: Vec<String>| -> Vec<String> {
        v.into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    };
    if let Some(claim) = req.role_claim {
        candidate.role_claim = if claim.trim().is_empty() {
            "groups".to_string()
        } else {
            claim.trim().to_string()
        };
    }
    if let Some(g) = req.admin_groups {
        candidate.admin_groups = clean_groups(g);
    }
    if let Some(g) = req.operator_groups {
        candidate.operator_groups = clean_groups(g);
    }
    if let Some(r) = req.default_role {
        candidate.default_role = r;
    }
    if let Some(v) = req.auto_provision_users {
        candidate.auto_provision_users = v;
    }
    if let Some(v) = req.sync_role_on_login {
        candidate.sync_role_on_login = v;
    }
    if let Some(v) = req.require_verified_email {
        candidate.require_verified_email = v;
    }

    state.db.set_sso_provider_stored(&candidate).await?;
    Ok(Json(candidate.to_view(false)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportGoogleOAuthRequest {
    pub credentials_json: serde_json::Value,
    #[serde(default)]
    pub redirect_uri: Option<String>,
    #[serde(default)]
    pub apply: bool,
}

pub async fn import_google_oauth_json(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ImportGoogleOAuthRequest>,
) -> ApiResult<GoogleOAuthImportResponse> {
    let parsed_doc: serde_json::Value = match req.credentials_json {
        serde_json::Value::String(s) => serde_json::from_str(&s)
            .map_err(|e| ApiError::bad_request(format!("Invalid Google OAuth JSON: {e}")))?,
        other => other,
    };

    let (client_obj, is_installed) = if let Some(web) = parsed_doc.get("web").and_then(|v| v.as_object()) {
        (web, false)
    } else if let Some(inst) = parsed_doc.get("installed").and_then(|v| v.as_object()) {
        (inst, true)
    } else if let Some(obj) = parsed_doc.as_object().filter(|o| o.contains_key("client_id")) {
        (obj, false)
    } else {
        return Err(ApiError::bad_request(
            "Google OAuth JSON must contain a 'web' (or 'installed') client object with 'client_id'",
        ));
    };

    let client_id = client_obj
        .get("client_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_request("Google OAuth JSON is missing 'client_id'"))?
        .to_string();
    let client_secret = client_obj
        .get("client_secret")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let redirect_uris: Vec<String> = client_obj
        .get("redirect_uris")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let (existing_google, env_managed) = effective_sso_provider(&state, "google")
        .await?
        .unwrap_or_else(|| {
            (
                SsoProviderStoredConfig::default_for("google", SsoProviderKind::Google),
                false,
            )
        });

    let expected_callback_url = if let Some(explicit) = req
        .redirect_uri
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        validate_oidc_url(explicit, "redirectUri").map_err(ApiError::bad_request)?;
        explicit.to_string()
    } else if !existing_google.redirect_uri.trim().is_empty() {
        existing_google.redirect_uri.trim().to_string()
    } else {
        let host = headers
            .get(HOST)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("localhost:8484");
        let scheme = if is_https_request(&headers) {
            "https"
        } else {
            "http"
        };
        format!("{scheme}://{host}{}/api/v1/auth/sso/google/callback",state.runtime.base_path)
    };

    let callback_matched = redirect_uris.iter().any(|u| u == &expected_callback_url);
    let mut warnings = Vec::new();
    if is_installed {
        warnings.push(
            "Imported JSON is an 'installed' desktop client; Google Cloud Console 'Web application' credentials are recommended for Helm."
                .to_string(),
        );
    }
    if client_secret.is_empty() {
        warnings.push(
            "Imported JSON does not include a 'client_secret'; Google Web OAuth clients normally require a client secret."
                .to_string(),
        );
    }
    if redirect_uris.is_empty() {
        warnings.push(format!(
            "Imported JSON has no redirect_uris. Add '{expected_callback_url}' under Authorized redirect URIs in Google Cloud Console."
        ));
    } else if !callback_matched {
        warnings.push(format!(
            "Callback URL mismatch: expected '{expected_callback_url}', but Google JSON lists [{}].",
            redirect_uris.join(", ")
        ));
    }

    let mut applied = false;
    let mut updated_view = None;
    if req.apply {
        if env_managed {
            return Err(ApiError::conflict(
                "SSO provider 'google' is managed via environment variables and cannot be edited",
            ));
        }
        let mut next = existing_google;
        next.client_id = client_id.clone();
        if !client_secret.is_empty() {
            next.client_secret = client_secret.clone();
        }
        if let Some(explicit) = req
            .redirect_uri
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            next.redirect_uri = explicit.to_string();
        }
        state.db.set_sso_provider_stored(&next).await?;
        applied = true;
        updated_view = Some(next.to_view(false));
    }

    Ok(Json(GoogleOAuthImportResponse {
        client_id,
        has_client_secret: !client_secret.is_empty(),
        redirect_uris,
        expected_callback_url,
        callback_matched,
        warnings,
        applied,
        provider: updated_view,
    }))
}

// ─── Multi-Provider Auth Flow (Login, Link, Unlink & Callback) ──────────────

async fn prepare_sso_authorization(
    state: &AppState,
    provider_id: &str,
    headers: &HeaderMap,
    link_user_id: Option<String>,
    legacy_oidc_route: bool,
) -> Result<(String, String)> {
    let norm = validate_provider_id(provider_id).map_err(|e| anyhow!(e))?;
    let Some((cfg, _)) = effective_sso_provider(state, &norm).await? else {
        return Err(anyhow!("SSO provider '{norm}' is not configured"));
    };
    if !cfg.enabled {
        return Err(anyhow!("SSO provider '{}' is disabled", cfg.display_name));
    }
    if link_user_id.is_none() && !cfg.allow_new_signins {
        return Err(anyhow!(
            "New sign-ins are disabled for SSO provider '{}'",
            cfg.display_name
        ));
    }
    if !cfg.is_configured() {
        return Err(anyhow!(
            "SSO provider '{}' is missing required client configuration",
            cfg.display_name
        ));
    }

    let redirect_uri = resolve_provider_redirect_uri(&state.runtime.base_path, &cfg, headers, legacy_oidc_route)?;
    let state_token = random_urlsafe_token(32);
    let nonce = random_urlsafe_token(32);
    let code_verifier = random_urlsafe_token(32);
    let code_challenge = pkce_challenge_s256(&code_verifier);

    let (auth_url_str, issuer_for_state) = match cfg.kind {
        SsoProviderKind::Github => {
            let base = cfg.effective_issuer_url();
            let auth_endpoint = format!("{base}/login/oauth/authorize");
            validate_oidc_url(&auth_endpoint, "authorization_endpoint").map_err(|e| anyhow!(e))?;
            let mut auth_url = Url::parse(&auth_endpoint)
                .map_err(|_| anyhow!("Invalid GitHub authorization endpoint"))?;
            let scopes = if cfg.scopes.trim().is_empty() {
                "read:user user:email"
            } else {
                cfg.scopes.trim()
            };
            auth_url
                .query_pairs_mut()
                .append_pair("client_id", cfg.client_id.trim())
                .append_pair("redirect_uri", &redirect_uri)
                .append_pair("scope", scopes)
                .append_pair("state", &state_token)
                .append_pair("code_challenge", &code_challenge)
                .append_pair("code_challenge_method", "S256");
            (auth_url.to_string(), base)
        }
        SsoProviderKind::Google | SsoProviderKind::Entra | SsoProviderKind::Oidc => {
            let client = oidc_http_client()?;
            let eff_issuer = cfg.effective_issuer_url();
            let discovery =
                fetch_discovery(&client, &eff_issuer, is_entra_multitenant(&cfg)).await?;
            let mut auth_url = Url::parse(&discovery.authorization_endpoint)
                .map_err(|_| anyhow!("Invalid provider authorization_endpoint"))?;
            let scopes = if cfg.scopes.trim().is_empty() {
                "openid email profile"
            } else {
                cfg.scopes.trim()
            };
            auth_url
                .query_pairs_mut()
                .append_pair("response_type", "code")
                .append_pair("client_id", cfg.client_id.trim())
                .append_pair("redirect_uri", &redirect_uri)
                .append_pair("scope", scopes)
                .append_pair("state", &state_token)
                .append_pair("nonce", &nonce)
                .append_pair("code_challenge", &code_challenge)
                .append_pair("code_challenge_method", "S256");
            (auth_url.to_string(), discovery.issuer)
        }
    };

    state.oidc_states.insert(
        state_token.clone(),
        PendingOidcAuth {
            provider_id: norm,
            nonce,
            code_verifier,
            redirect_uri,
            issuer: issuer_for_state,
            link_user_id,
            created_at: Instant::now(),
        },
    )?;

    Ok((auth_url_str, state_token))
}

async fn start_sso_browser_flow(
    state: &AppState,
    provider_id: &str,
    headers: &HeaderMap,
    link_user_id: Option<String>,
    legacy_oidc_route: bool,
) -> Response {
    let secure = is_https_request(headers);
    let (auth_url, state_token) = match prepare_sso_authorization(
        state,
        provider_id,
        headers,
        link_user_id,
        legacy_oidc_route,
    )
    .await
    {
        Ok(pair) => pair,
        Err(e) => return redirect_with_error(&state.runtime.base_path, &e.to_string(), secure),
    };
    let Ok(loc) = HeaderValue::from_str(&auth_url) else {
        return redirect_with_error(&state.runtime.base_path, "Failed to build SSO redirect URL", secure);
    };
    let mut resp = (StatusCode::FOUND, [(LOCATION, loc)]).into_response();
    resp.headers_mut().append(
        SET_COOKIE,
        build_oidc_state_cookie(&state.runtime.base_path, &state_token, OIDC_STATE_TTL.as_secs() as i64, secure),
    );
    resp
}

pub async fn sso_provider_login_get(
    State(state): State<AppState>,
    AxumPath(provider): AxumPath<String>,
    headers: HeaderMap,
) -> Response {
    start_sso_browser_flow(&state, &provider, &headers, None, false).await
}

pub async fn sso_provider_login_post(
    State(state): State<AppState>,
    AxumPath(provider): AxumPath<String>,
    headers: HeaderMap,
) -> std::result::Result<Response, ApiError> {
    let secure = is_https_request(&headers);
    let (auth_url, state_token) =
        prepare_sso_authorization(&state, &provider, &headers, None, false)
            .await
            .map_err(|e| ApiError::bad_request(e.to_string()))?;
    let mut resp = Json(json!({
        "provider": provider.trim().to_ascii_lowercase(),
        "authorizationUrl": auth_url,
    }))
    .into_response();
    resp.headers_mut().append(
        SET_COOKIE,
        build_oidc_state_cookie(&state.runtime.base_path, &state_token, OIDC_STATE_TTL.as_secs() as i64, secure),
    );
    Ok(resp)
}

pub async fn sso_provider_link_get(
    State(state): State<AppState>,
    AxumPath(provider): AxumPath<String>,
    headers: HeaderMap,
) -> Response {
    let secure = is_https_request(&headers);
    let user = match resolve_request_identity(&state, &headers).await {
        Ok(Some(id)) => match id.user {
            Some(u) => u,
            None => return redirect_with_error(&state.runtime.base_path, "Account linking requires a user session", secure),
        },
        _ => return redirect_with_error(&state.runtime.base_path, "Sign in before linking an SSO provider", secure),
    };
    start_sso_browser_flow(&state, &provider, &headers, Some(user.id), false).await
}

pub async fn sso_provider_link_post(
    State(state): State<AppState>,
    AxumPath(provider): AxumPath<String>,
    headers: HeaderMap,
) -> std::result::Result<Response, ApiError> {
    let secure = is_https_request(&headers);
    let identity = resolve_request_identity(&state, &headers)
        .await?
        .ok_or_else(|| ApiError(StatusCode::UNAUTHORIZED, "Authentication required".into()))?;
    let user = identity
        .user
        .ok_or_else(|| ApiError::bad_request("Account linking requires a user session"))?;
    let (auth_url, state_token) =
        prepare_sso_authorization(&state, &provider, &headers, Some(user.id), false)
            .await
            .map_err(|e| ApiError::bad_request(e.to_string()))?;
    let mut resp = Json(json!({
        "provider": provider.trim().to_ascii_lowercase(),
        "authorizationUrl": auth_url,
    }))
    .into_response();
    resp.headers_mut().append(
        SET_COOKIE,
        build_oidc_state_cookie(&state.runtime.base_path, &state_token, OIDC_STATE_TTL.as_secs() as i64, secure),
    );
    Ok(resp)
}

pub async fn sso_provider_unlink(
    State(state): State<AppState>,
    AxumPath(provider): AxumPath<String>,
    headers: HeaderMap,
) -> ApiResult<UserLoginMethodsView> {
    let identity = resolve_request_identity(&state, &headers)
        .await?
        .ok_or_else(|| ApiError(StatusCode::UNAUTHORIZED, "Authentication required".into()))?;
    let user = identity
        .user
        .ok_or_else(|| ApiError::bad_request("Unlinking an SSO provider requires a user session"))?;
    let removed = state
        .db
        .unlink_sso_identity(&user.id, &provider)
        .await
        .map_err(ApiError::conflict)?;
    if !removed {
        return Err(ApiError::not_found(
            "No linked identity found for this SSO provider",
        ));
    }
    let view = state
        .db
        .detailed_login_methods(&user.id)
        .await?
        .ok_or_else(|| ApiError::not_found("User not found"))?;
    Ok(Json(view))
}

pub async fn sso_provider_callback(
    State(state): State<AppState>,
    AxumPath(provider): AxumPath<String>,
    headers: HeaderMap,
    Query(q): Query<OidcCallbackQuery>,
) -> Response {
    handle_sso_callback(&state, &provider, &headers, q).await
}

struct VerifiedExternalIdentity {
    issuer: String,
    subject: String,
    preferred_username: String,
    email: Option<String>,
    email_verified: bool,
    mapped_role: UserRole,
}

async fn exchange_github_identity(
    client: &reqwest::Client,
    cfg: &SsoProviderStoredConfig,
    code: &str,
    pending: &PendingOidcAuth,
) -> Result<VerifiedExternalIdentity> {
    let base = cfg.effective_issuer_url();
    if normalize_issuer(&base) != normalize_issuer(&pending.issuer) {
        return Err(anyhow!("GitHub OAuth base URL changed during login flow"));
    }
    let token_url = format!("{base}/login/oauth/access_token");
    validate_oidc_url(&token_url, "token_endpoint").map_err(|e| anyhow!(e))?;

    let token_resp = client
        .post(&token_url)
        .header(ACCEPT, "application/json")
        .form(&[
            ("client_id", cfg.client_id.trim()),
            ("client_secret", cfg.client_secret.trim()),
            ("code", code),
            ("redirect_uri", pending.redirect_uri.as_str()),
            ("code_verifier", pending.code_verifier.as_str()),
        ])
        .send()
        .await
        .map_err(|e| anyhow!("GitHub token exchange failed: {e}"))?;
    if !token_resp.status().is_success() {
        return Err(anyhow!(
            "GitHub token endpoint returned HTTP {}",
            token_resp.status().as_u16()
        ));
    }
    let token_body: GithubTokenResponse = token_resp
        .json()
        .await
        .map_err(|e| anyhow!("Invalid GitHub token JSON: {e}"))?;
    if let Some(err) = token_body.error {
        let desc = token_body.error_description.unwrap_or(err);
        return Err(anyhow!("GitHub rejected OAuth token exchange: {desc}"));
    }
    let Some(access_token) = token_body
        .access_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Err(anyhow!("GitHub token response omitted access_token"));
    };

    let api_base = if !cfg.api_base_url.trim().is_empty() {
        normalize_issuer(&cfg.api_base_url)
    } else if base.eq_ignore_ascii_case("https://github.com") {
        "https://api.github.com".to_string()
    } else {
        format!("{base}/api")
    };
    validate_oidc_url(&api_base, "apiBaseUrl").map_err(|e| anyhow!(e))?;

    let user_resp = client
        .get(format!("{api_base}/user"))
        .header(AUTHORIZATION, format!("Bearer {access_token}"))
        .header(USER_AGENT, "Helm-Media-Engine")
        .header(ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| anyhow!("Failed to fetch GitHub user profile: {e}"))?;
    if !user_resp.status().is_success() {
        return Err(anyhow!(
            "GitHub user endpoint returned HTTP {}",
            user_resp.status().as_u16()
        ));
    }
    let profile: GithubUserProfile = user_resp
        .json()
        .await
        .map_err(|e| anyhow!("Invalid GitHub user profile JSON: {e}"))?;

    let mut resolved_email: Option<String> = profile
        .email
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut email_is_verified = false;

    if let Ok(emails_resp) = client
        .get(format!("{api_base}/user/emails"))
        .header(AUTHORIZATION, format!("Bearer {access_token}"))
        .header(USER_AGENT, "Helm-Media-Engine")
        .header(ACCEPT, "application/vnd.github+json")
        .send()
        .await
    {
        if emails_resp.status().is_success() {
            if let Ok(emails) = emails_resp.json::<Vec<GithubEmailEntry>>().await {
                if let Some(primary) = emails
                    .iter()
                    .find(|e| e.primary && e.verified && !e.email.trim().is_empty())
                {
                    resolved_email = Some(primary.email.trim().to_string());
                    email_is_verified = true;
                } else if let Some(any_verified) =
                    emails.iter().find(|e| e.verified && !e.email.trim().is_empty())
                {
                    resolved_email = Some(any_verified.email.trim().to_string());
                    email_is_verified = true;
                }
            }
        }
    }

    if cfg.require_verified_email && (!email_is_verified || resolved_email.is_none()) {
        return Err(anyhow!("A verified provider email is required"));
    }

    let preferred_username = if !profile.login.trim().is_empty() {
        profile.login.trim().to_string()
    } else if let Some(name) = profile.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        name.to_string()
    } else {
        format!("gh_{}", profile.id)
    };

    Ok(VerifiedExternalIdentity {
        issuer: base,
        subject: profile.id.to_string(),
        preferred_username,
        email: resolved_email,
        email_verified: email_is_verified,
        mapped_role: cfg.default_role,
    })
}

async fn exchange_oidc_identity(
    client: &reqwest::Client,
    cfg: &SsoProviderStoredConfig,
    code: &str,
    pending: &PendingOidcAuth,
) -> Result<VerifiedExternalIdentity> {
    let allow_tenant_template = is_entra_multitenant(cfg);
    let eff_issuer = cfg.effective_issuer_url();
    let discovery = fetch_discovery(client, &eff_issuer, allow_tenant_template).await?;
    if normalize_issuer(&discovery.issuer) != normalize_issuer(&pending.issuer) {
        return Err(anyhow!("OIDC issuer changed during login flow"));
    }

    let client_id = cfg.client_id.trim();
    let client_secret = cfg.client_secret.trim();
    let use_basic_auth = !client_secret.is_empty()
        && match discovery.token_endpoint_auth_methods_supported.as_deref() {
            None | Some([]) => true,
            Some(methods) => {
                methods.iter().any(|m| m == "client_secret_basic")
                    || !methods.iter().any(|m| m == "client_secret_post")
            }
        };

    let mut form_params: Vec<(&str, String)> = vec![
        ("grant_type", "authorization_code".to_string()),
        ("code", code.to_string()),
        ("redirect_uri", pending.redirect_uri.clone()),
        ("code_verifier", pending.code_verifier.clone()),
    ];
    let mut token_req = client.post(&discovery.token_endpoint);
    if use_basic_auth {
        let enc_id: String = url::form_urlencoded::byte_serialize(client_id.as_bytes()).collect();
        let enc_sec: String =
            url::form_urlencoded::byte_serialize(client_secret.as_bytes()).collect();
        let creds = base64::engine::general_purpose::STANDARD.encode(format!("{enc_id}:{enc_sec}"));
        token_req = token_req.header(AUTHORIZATION, format!("Basic {creds}"));
    } else {
        form_params.push(("client_id", client_id.to_string()));
        if !client_secret.is_empty() {
            form_params.push(("client_secret", client_secret.to_string()));
        }
    }
    let token_resp = token_req
        .form(&form_params)
        .send()
        .await
        .map_err(|e| anyhow!("Token exchange failed: {e}"))?;
    if !token_resp.status().is_success() {
        return Err(anyhow!(
            "OIDC token endpoint returned HTTP {}",
            token_resp.status().as_u16()
        ));
    }
    let token_body: OidcTokenResponse = token_resp
        .json()
        .await
        .map_err(|e| anyhow!("Invalid token response JSON: {e}"))?;
    let Some(id_token) = token_body.id_token.as_deref() else {
        return Err(anyhow!("OIDC token response did not include an id_token"));
    };

    let header = decode_header(id_token).map_err(|e| anyhow!("Invalid ID token header: {e}"))?;
    if !is_allowed_asymmetric_alg(header.alg) {
        return Err(anyhow!(
            "Unsupported or insecure ID token algorithm: {:?}",
            header.alg
        ));
    }

    let jwks_resp = client
        .get(&discovery.jwks_uri)
        .send()
        .await
        .map_err(|e| anyhow!("Failed to fetch OIDC JWKS: {e}"))?;
    if !jwks_resp.status().is_success() {
        return Err(anyhow!(
            "OIDC JWKS endpoint returned HTTP {}",
            jwks_resp.status().as_u16()
        ));
    }
    let jwks: JwkSet = jwks_resp
        .json()
        .await
        .map_err(|e| anyhow!("Invalid OIDC JWKS JSON: {e}"))?;
    let Some(jwk) = select_jwk(&jwks, header.kid.as_deref()) else {
        return Err(anyhow!("No matching signing key found in OIDC JWKS"));
    };
    let decoding_key =
        DecodingKey::from_jwk(jwk).map_err(|e| anyhow!("Invalid JWK signing key: {e}"))?;

    let mut validation = Validation::new(header.alg);
    validation.leeway = 60;
    let is_templated_issuer = allow_tenant_template && discovery.issuer.contains("{tenantid}");
    if !is_templated_issuer {
        validation.set_issuer(&[discovery.issuer.as_str()]);
    }
    validation.set_audience(&[client_id]);
    validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);

    let token_data = decode::<serde_json::Value>(id_token, &decoding_key, &validation)
        .map_err(|e| anyhow!("ID token verification failed: {e}"))?;
    let claims = token_data.claims;

    let verified_issuer = if is_templated_issuer {
        let Some(tid) = claims
            .get("tid")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Err(anyhow!("Microsoft Entra ID token is missing required tid claim"));
        };
        let expected_iss = normalize_issuer(&discovery.issuer.replace("{tenantid}", tid));
        let token_iss = claims
            .get("iss")
            .and_then(|v| v.as_str())
            .map(normalize_issuer)
            .unwrap_or_default();
        if token_iss != expected_iss {
            return Err(anyhow!(
                "Entra ID token issuer '{token_iss}' does not match tenant issuer '{expected_iss}'"
            ));
        }
        expected_iss
    } else {
        discovery.issuer
    };

    let Some(token_nonce) = claims.get("nonce").and_then(|v| v.as_str()) else {
        return Err(anyhow!("ID token is missing required nonce claim"));
    };
    if !ct_eq(token_nonce, &pending.nonce) {
        return Err(anyhow!("ID token nonce mismatch"));
    }

    let Some(subject) = claims
        .get("sub")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Err(anyhow!("ID token is missing sub claim"));
    };
    let email = claims
        .get("email")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let email_is_verified = verified_email(&claims);
    if cfg.require_verified_email && !email_is_verified {
        return Err(anyhow!("A verified provider email is required"));
    }

    let preferred_username = claims
        .get("preferred_username")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            email
                .as_deref()
                .and_then(|e| e.split('@').next())
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            claims
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or(subject)
        .to_string();

    let mapped_role = map_provider_role(cfg, &claims);

    Ok(VerifiedExternalIdentity {
        issuer: verified_issuer,
        subject: subject.to_string(),
        preferred_username,
        email,
        email_verified: email_is_verified,
        mapped_role,
    })
}

async fn handle_sso_callback(
    state: &AppState,
    provider_id: &str,
    headers: &HeaderMap,
    q: OidcCallbackQuery,
) -> Response {
    let secure = is_https_request(headers);
    if let Some(err_code) = q.error.as_deref() {
        let desc = q.error_description.as_deref().unwrap_or(err_code);
        return redirect_with_error(&state.runtime.base_path, &format!("SSO provider rejected sign-in: {desc}"), secure);
    }

    let Some(code) = q.code.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return redirect_with_error(&state.runtime.base_path, "Missing authorization code in SSO callback", secure);
    };
    let Some(state_param) = q.state.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return redirect_with_error(&state.runtime.base_path, "Missing state parameter in SSO callback", secure);
    };
    let Some(cookie_state) = extract_cookie(headers, OIDC_STATE_COOKIE_NAME) else {
        return redirect_with_error(&state.runtime.base_path,
            "Missing OIDC state cookie (session expired or blocked)",
            secure,
        );
    };
    if !ct_eq(state_param, &cookie_state) {
        return redirect_with_error(&state.runtime.base_path, "OIDC state mismatch (possible CSRF attempt)", secure);
    }
    let Some(pending) = state.oidc_states.take(state_param) else {
        return redirect_with_error(&state.runtime.base_path, "SSO login state expired or already consumed", secure);
    };

    let norm_provider = provider_id.trim().to_ascii_lowercase();
    if pending.provider_id != norm_provider {
        return redirect_with_error(&state.runtime.base_path, "SSO callback provider mismatch", secure);
    }

    let cfg = match effective_sso_provider(state, &norm_provider).await {
        Ok(Some((c, _))) => c,
        Ok(None) => return redirect_with_error(&state.runtime.base_path, "SSO provider not configured", secure),
        Err(e) => return redirect_with_error(&state.runtime.base_path, &format!("Failed to load SSO config: {e}"), secure),
    };
    if !cfg.enabled {
        return redirect_with_error(&state.runtime.base_path, "SSO sign-in is disabled for this provider", secure);
    }
    if pending.link_user_id.is_none() && !cfg.allow_new_signins {
        return redirect_with_error(&state.runtime.base_path, "New sign-ins are disabled for this SSO provider", secure);
    }

    let client = match oidc_http_client() {
        Ok(c) => c,
        Err(e) => return redirect_with_error(&state.runtime.base_path, &e.to_string(), secure),
    };

    let identity = match cfg.kind {
        SsoProviderKind::Github => exchange_github_identity(&client, &cfg, code, &pending).await,
        SsoProviderKind::Google | SsoProviderKind::Entra | SsoProviderKind::Oidc => {
            exchange_oidc_identity(&client, &cfg, code, &pending).await
        }
    };
    let identity = match identity {
        Ok(id) => id,
        Err(e) => return redirect_with_error(&state.runtime.base_path, &e.to_string(), secure),
    };

    // Account-linking flow: verify the caller still holds the exact same signed-in session.
    if let Some(link_uid) = pending.link_user_id.as_deref() {
        let current_uid = match resolve_request_identity(state, headers).await {
            Ok(Some(id)) => id.user.map(|u| u.id),
            _ => None,
        };
        if current_uid.as_deref() != Some(link_uid) {
            return redirect_with_error(&state.runtime.base_path,
                "Active user session changed during SSO account linking",
                secure,
            );
        }
        if let Err(e) = state
            .db
            .link_sso_identity(
                link_uid,
                &cfg.id,
                &identity.issuer,
                &identity.subject,
                identity.email.as_deref(),
            )
            .await
        {
            return redirect_with_error(&state.runtime.base_path, &e.to_string(), secure);
        }
        return redirect_with_linked(&state.runtime.base_path, &cfg.id, secure);
    }

    // Standard SSO sign-in flow
    let user = match state
        .db
        .resolve_or_provision_sso_user(
            &cfg.id,
            &identity.issuer,
            &identity.subject,
            &identity.preferred_username,
            identity.email.as_deref(),
            identity.email_verified,
            identity.mapped_role,
            cfg.auto_provision_users,
            cfg.sync_role_on_login,
        )
        .await
    {
        Ok(Some(u)) => u,
        Ok(None) => {
            return redirect_with_error(&state.runtime.base_path,
                "No linked Helm account exists for this SSO identity and auto-provisioning is disabled",
                secure,
            );
        }
        Err(e) => {
            return redirect_with_error(&state.runtime.base_path, &format!("Failed to provision SSO user: {e}"), secure);
        }
    };

    let session_token = match state
        .db
        .create_session_with_method(&user.id, SESSION_TTL_DAYS, "sso", Some(&cfg.id))
        .await
    {
        Ok(t) => t,
        Err(e) => return redirect_with_error(&state.runtime.base_path, &format!("Failed to create session: {e}"), secure),
    };

    let mut resp = (StatusCode::FOUND, [(LOCATION, format!("{}/", state.runtime.base_path))]).into_response();
    resp.headers_mut()
        .append(SET_COOKIE, build_oidc_state_cookie(&state.runtime.base_path, "", 0, secure));
    resp.headers_mut().append(
        SET_COOKIE,
        build_signed_session_cookie(state, &session_token, SESSION_TTL_DAYS * 86_400, secure),
    );
    resp
}
