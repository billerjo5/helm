use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use argon2::password_hash::rand_core::{OsRng, RngCore};
use axum::extract::{Query, State};
use axum::http::header::{HOST, LOCATION, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use helm_core::{OidcConfigView, OidcStoredConfig, UpdateOidcConfigRequest, UserRole};
use jsonwebtoken::jwk::{Jwk, JwkSet};
use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use url::Url;

use crate::auth::{build_signed_session_cookie, extract_cookie, is_https_request, SESSION_TTL_DAYS};
use crate::{ApiError, ApiResult, AppState};

const OIDC_STATE_COOKIE_NAME: &str = "helm_oidc_state";
const OIDC_STATE_TTL: Duration = Duration::from_secs(600);
const MAX_PENDING_OIDC_STATES: usize = 256;

#[derive(Debug, Clone)]
pub struct PendingOidcAuth {
    pub nonce: String,
    pub code_verifier: String,
    pub redirect_uri: String,
    pub issuer: String,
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
            return Err(anyhow!("Too many concurrent SSO login attempts; try again shortly"));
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

fn build_oidc_state_cookie(value: &str, max_age_secs: i64, secure: bool) -> HeaderValue {
    let mut s = format!(
        "{OIDC_STATE_COOKIE_NAME}={value}; HttpOnly; SameSite=Lax; Path=/api/v1/auth/oidc; Max-Age={max_age_secs}"
    );
    if secure {
        s.push_str("; Secure");
    }
    HeaderValue::from_str(&s).unwrap_or_else(|_| {
        HeaderValue::from_static(
            "helm_oidc_state=; HttpOnly; SameSite=Lax; Path=/api/v1/auth/oidc; Max-Age=0",
        )
    })
}

fn redirect_with_error(msg: &str, secure: bool) -> Response {
    let mut url = Url::parse("http://helm.local/").expect("static base url");
    url.query_pairs_mut().append_pair("oidc_error", msg);
    let loc = format!("/?{}", url.query().unwrap_or(""));
    let mut resp = (
        StatusCode::FOUND,
        [(
            LOCATION,
            HeaderValue::from_str(&loc).unwrap_or_else(|_| HeaderValue::from_static("/")),
        )],
    )
        .into_response();
    resp.headers_mut()
        .append(SET_COOKIE, build_oidc_state_cookie("", 0, secure));
    resp
}

fn resolve_redirect_uri(cfg: &OidcStoredConfig, headers: &HeaderMap) -> Result<String> {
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
        .ok_or_else(|| anyhow!("OIDC redirectUri is not configured and Host header is missing"))?;
    let scheme = if is_https_request(headers) {
        "https"
    } else {
        "http"
    };
    let derived = format!("{scheme}://{host}/api/v1/auth/oidc/callback");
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

async fn fetch_discovery(client: &reqwest::Client, issuer_url: &str) -> Result<OidcDiscoveryDoc> {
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
    if normalize_issuer(&doc.issuer) != base {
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
        // Treat scalar string claims as a single exact group name (never split on spaces/commas)
        // so a group like "Media Admin" cannot accidentally match an "Admin" rule.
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

// ─── HTTP Handlers ───────────────────────────────────────────────────────────

pub async fn get_oidc_config(State(state): State<AppState>) -> ApiResult<OidcConfigView> {
    let cfg = state.db.get_oidc_config().await?;
    Ok(Json(cfg.to_view()))
}

pub async fn update_oidc_config(
    State(state): State<AppState>,
    Json(req): Json<UpdateOidcConfigRequest>,
) -> ApiResult<OidcConfigView> {
    let existing = state.db.get_oidc_config().await?;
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
        // Never silently forward an old client secret to a changed issuer/clientId.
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
        require_verified_email: req.require_verified_email.unwrap_or(existing.require_verified_email),
    };

    state.db.set_oidc_config(&stored).await?;
    Ok(Json(stored.to_view()))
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

pub async fn oidc_login(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let secure = is_https_request(&headers);
    let cfg = match state.db.get_oidc_config().await {
        Ok(c) => c,
        Err(e) => return redirect_with_error(&format!("Failed to load OIDC config: {e}"), secure),
    };
    if !cfg.enabled {
        return redirect_with_error("OIDC sign-in is not enabled on this server", secure);
    }
    let redirect_uri = match resolve_redirect_uri(&cfg, &headers) {
        Ok(u) => u,
        Err(e) => return redirect_with_error(&e.to_string(), secure),
    };
    let client = match oidc_http_client() {
        Ok(c) => c,
        Err(e) => return redirect_with_error(&e.to_string(), secure),
    };
    let discovery = match fetch_discovery(&client, &cfg.issuer_url).await {
        Ok(d) => d,
        Err(e) => return redirect_with_error(&e.to_string(), secure),
    };

    let state_token = random_urlsafe_token(32);
    let nonce = random_urlsafe_token(32);
    let code_verifier = random_urlsafe_token(32);
    let code_challenge = pkce_challenge_s256(&code_verifier);

    if let Err(e) = state.oidc_states.insert(
        state_token.clone(),
        PendingOidcAuth {
            nonce: nonce.clone(),
            code_verifier,
            redirect_uri: redirect_uri.clone(),
            issuer: discovery.issuer.clone(),
            created_at: Instant::now(),
        },
    ) {
        return redirect_with_error(&e.to_string(), secure);
    }

    let mut auth_url = match Url::parse(&discovery.authorization_endpoint) {
        Ok(u) => u,
        Err(_) => return redirect_with_error("Invalid provider authorization_endpoint", secure),
    };
    auth_url
        .query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", cfg.client_id.trim())
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("scope", cfg.scopes.trim())
        .append_pair("state", &state_token)
        .append_pair("nonce", &nonce)
        .append_pair("code_challenge", &code_challenge)
        .append_pair("code_challenge_method", "S256");

    let Ok(loc) = HeaderValue::from_str(auth_url.as_str()) else {
        return redirect_with_error("Failed to build OIDC redirect URL", secure);
    };
    let mut resp = (StatusCode::FOUND, [(LOCATION, loc)]).into_response();
    resp.headers_mut().append(
        SET_COOKIE,
        build_oidc_state_cookie(&state_token, OIDC_STATE_TTL.as_secs() as i64, secure),
    );
    resp
}

pub async fn oidc_callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<OidcCallbackQuery>,
) -> Response {
    let secure = is_https_request(&headers);
    if let Some(err_code) = q.error.as_deref() {
        let desc = q.error_description.as_deref().unwrap_or(err_code);
        return redirect_with_error(&format!("SSO provider rejected sign-in: {desc}"), secure);
    }

    let Some(code) = q.code.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return redirect_with_error("Missing authorization code in OIDC callback", secure);
    };
    let Some(state_param) = q.state.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return redirect_with_error("Missing state parameter in OIDC callback", secure);
    };
    let Some(cookie_state) = extract_cookie(&headers, OIDC_STATE_COOKIE_NAME) else {
        return redirect_with_error("Missing OIDC state cookie (session expired or blocked)", secure);
    };
    if !ct_eq(state_param, &cookie_state) {
        return redirect_with_error("OIDC state mismatch (possible CSRF attempt)", secure);
    }
    let Some(pending) = state.oidc_states.take(state_param) else {
        return redirect_with_error("OIDC login state expired or already consumed", secure);
    };

    let cfg = match state.db.get_oidc_config().await {
        Ok(c) => c,
        Err(e) => return redirect_with_error(&format!("Failed to load OIDC config: {e}"), secure),
    };
    if !cfg.enabled {
        return redirect_with_error("OIDC sign-in is disabled", secure);
    }

    let client = match oidc_http_client() {
        Ok(c) => c,
        Err(e) => return redirect_with_error(&e.to_string(), secure),
    };
    let discovery = match fetch_discovery(&client, &cfg.issuer_url).await {
        Ok(d) => d,
        Err(e) => return redirect_with_error(&e.to_string(), secure),
    };
    if normalize_issuer(&discovery.issuer) != normalize_issuer(&pending.issuer) {
        return redirect_with_error("OIDC issuer changed during login flow", secure);
    }

    // Exchange authorization code + PKCE verifier for tokens.
    // Honor the IdP's advertised `token_endpoint_auth_methods_supported` (OIDC Core defaults to
    // `client_secret_basic` when omitted; fall back to `client_secret_post` only when Basic is
    // not advertised and Post is supported).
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
        // RFC 6749 §2.3.1: application/x-www-form-urlencoded encode client_id & client_secret
        // before base64 encoding for HTTP Basic authentication.
        let enc_id: String = url::form_urlencoded::byte_serialize(client_id.as_bytes()).collect();
        let enc_sec: String =
            url::form_urlencoded::byte_serialize(client_secret.as_bytes()).collect();
        let creds = base64::engine::general_purpose::STANDARD.encode(format!("{enc_id}:{enc_sec}"));
        token_req = token_req.header(axum::http::header::AUTHORIZATION, format!("Basic {creds}"));
    } else {
        form_params.push(("client_id", client_id.to_string()));
        if !client_secret.is_empty() {
            form_params.push(("client_secret", client_secret.to_string()));
        }
    }
    let token_resp = match token_req.form(&form_params).send().await {
        Ok(r) => r,
        Err(e) => return redirect_with_error(&format!("Token exchange failed: {e}"), secure),
    };
    if !token_resp.status().is_success() {
        return redirect_with_error(
            &format!(
                "OIDC token endpoint returned HTTP {}",
                token_resp.status().as_u16()
            ),
            secure,
        );
    }
    let token_body: OidcTokenResponse = match token_resp.json().await {
        Ok(t) => t,
        Err(e) => return redirect_with_error(&format!("Invalid token response JSON: {e}"), secure),
    };
    let Some(id_token) = token_body.id_token.as_deref() else {
        return redirect_with_error("OIDC token response did not include an id_token", secure);
    };

    // Inspect header & enforce asymmetric JWK verification only (block HS* / none downgrade)
    let header = match decode_header(id_token) {
        Ok(h) => h,
        Err(e) => return redirect_with_error(&format!("Invalid ID token header: {e}"), secure),
    };
    if !is_allowed_asymmetric_alg(header.alg) {
        return redirect_with_error(
            &format!("Unsupported or insecure ID token algorithm: {:?}", header.alg),
            secure,
        );
    }

    let jwks_resp = match client.get(&discovery.jwks_uri).send().await {
        Ok(r) => r,
        Err(e) => return redirect_with_error(&format!("Failed to fetch OIDC JWKS: {e}"), secure),
    };
    if !jwks_resp.status().is_success() {
        return redirect_with_error(
            &format!(
                "OIDC JWKS endpoint returned HTTP {}",
                jwks_resp.status().as_u16()
            ),
            secure,
        );
    }
    let jwks: JwkSet = match jwks_resp.json().await {
        Ok(j) => j,
        Err(e) => return redirect_with_error(&format!("Invalid OIDC JWKS JSON: {e}"), secure),
    };
    let Some(jwk) = select_jwk(&jwks, header.kid.as_deref()) else {
        return redirect_with_error("No matching signing key found in OIDC JWKS", secure);
    };
    let decoding_key = match DecodingKey::from_jwk(jwk) {
        Ok(k) => k,
        Err(e) => return redirect_with_error(&format!("Invalid JWK signing key: {e}"), secure),
    };

    let mut validation = Validation::new(header.alg);
    validation.leeway = 60;
    validation.set_issuer(&[discovery.issuer.as_str()]);
    validation.set_audience(&[cfg.client_id.trim()]);
    validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);

    let token_data = match decode::<serde_json::Value>(id_token, &decoding_key, &validation) {
        Ok(d) => d,
        Err(e) => {
            return redirect_with_error(&format!("ID token verification failed: {e}"), secure);
        }
    };
    let claims = token_data.claims;

    // Strictly verify nonce to block token replay
    let Some(token_nonce) = claims.get("nonce").and_then(|v| v.as_str()) else {
        return redirect_with_error("ID token is missing required nonce claim", secure);
    };
    if !ct_eq(token_nonce, &pending.nonce) {
        return redirect_with_error("ID token nonce mismatch", secure);
    }

    let Some(subject) = claims
        .get("sub")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return redirect_with_error("ID token is missing sub claim", secure);
    };
    let email = claims
        .get("email")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if cfg.require_verified_email && !verified_email(&claims) {
        return redirect_with_error("A verified provider email is required", secure);
    }
    let preferred_username = claims
        .get("preferred_username")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| email.and_then(|e| e.split('@').next()).filter(|s| !s.is_empty()))
        .or_else(|| {
            claims
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or(subject);

    let mapped_role = map_oidc_role(&cfg, &claims);
    let user = match state
        .db
        .resolve_or_provision_oidc_user(
            &discovery.issuer,
            subject,
            preferred_username,
            email,
            mapped_role,
            cfg.auto_provision_users,
            cfg.sync_role_on_login,
        )
        .await
    {
        Ok(Some(u)) => u,
        Ok(None) => {
            return redirect_with_error(
                "No linked Helm account exists for this SSO identity and auto-provisioning is disabled",
                secure,
            );
        }
        Err(e) => {
            return redirect_with_error(&format!("Failed to provision SSO user: {e}"), secure);
        }
    };

    let session_token = match state
        .db
        .create_session_with_method(&user.id, SESSION_TTL_DAYS, "sso", Some("oidc"))
        .await
    {
        Ok(t) => t,
        Err(e) => return redirect_with_error(&format!("Failed to create session: {e}"), secure),
    };

    let mut resp = (StatusCode::FOUND, [(LOCATION, HeaderValue::from_static("/"))]).into_response();
    resp.headers_mut()
        .append(SET_COOKIE, build_oidc_state_cookie("", 0, secure));
    resp.headers_mut().append(
        SET_COOKIE,
        build_signed_session_cookie(&state, &session_token, SESSION_TTL_DAYS * 86_400, secure),
    );
    resp
}
