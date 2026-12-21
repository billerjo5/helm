use std::path::PathBuf;

use crate::ctl::{CtlOutput, HelmCtlClient};
use anyhow::{anyhow, ensure, Context, Result};
use clap::Subcommand;
use reqwest::Method;
use serde_json::{json, Map, Value};

fn parse_bool_flag(raw: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        other => Err(format!("Invalid boolean '{other}' (expected true/false)")),
    }
}

fn parse_sso_assignment(raw: &str) -> Result<(String, String)> {
    let Some((provider, email)) = raw.split_once(':') else {
        return Err(anyhow!(
            "Invalid --sso value '{raw}' (expected provider:email, e.g. google:user@example.com)"
        ));
    };
    let pid = provider.trim().to_ascii_lowercase();
    let em = email.trim().to_string();
    ensure!(
        !pid.is_empty() && em.contains('@'),
        "Invalid --sso value '{raw}' (expected provider:email)"
    );
    Ok((pid, em))
}

#[derive(Clone, Debug, Subcommand)]
pub enum User {
    /// List user accounts
    List {
        /// Show extended account metadata
        #[arg(long)]
        full: bool,
    },
    /// Inspect one user account
    Get {
        id: String,
        /// Optional comma-separated field subset to return
        #[arg(long, value_delimiter = ',')]
        keys: Vec<String>,
        /// Show extended metadata
        #[arg(long)]
        full: bool,
    },
    /// Create a user account (reads password from stdin unless --no-password-login or --sso-only is set). Default role is viewer.
    Create {
        username: String,
        #[arg(long,default_value="viewer",value_parser=["viewer","operator","admin"])]
        role: String,
        /// Create the account without a local password (requires at least one --sso provider:email)
        #[arg(long = "no-password-login")]
        no_password_login: bool,
        /// Enforce SSO-only sign-in so the user cannot enable local password login
        #[arg(long = "sso-only")]
        sso_only: bool,
        /// Pre-assign an SSO provider email (repeatable, format: provider:email)
        #[arg(long = "sso")]
        sso: Vec<String>,
    },
    /// Changing the role revokes all sessions for this account.
    SetRole {
        id: String,
        #[arg(value_parser=["viewer","operator","admin"])]
        role: Option<String>,
        /// Role flag alternative to positional role
        #[arg(long = "role", value_parser=["viewer","operator","admin"], conflicts_with = "role")]
        role_flag: Option<String>,
        /// Convenience flag to promote this account to admin
        #[arg(long, conflicts_with_all = ["role", "role_flag"])]
        admin: bool,
    },
    /// Administratively issue a one-time temporary password and revoke existing sessions.
    ResetPassword {
        id: String,
        /// Read a custom replacement password from stdin instead of generating a temporary password
        #[arg(long)]
        from_stdin: bool,
        /// Do not require the user to change the password on next sign-in
        #[arg(long)]
        no_require_change: bool,
    },
    /// Change your own password via a temporary login session (pipe JSON {"currentPassword","newPassword"} or two lines on stdin).
    Passwd {
        /// Account username to sign in and update
        #[arg(long)]
        username: String,
    },
    /// Inspect or update an account's sign-in methods (local password, SSO-only, provider emails).
    LoginMethods {
        id: String,
        /// Disable local password login for this account
        #[arg(long = "no-password-login", conflicts_with = "enable_password_login")]
        no_password_login: bool,
        /// Re-enable local password login (reads replacement password from stdin)
        #[arg(long = "enable-password-login")]
        enable_password_login: bool,
        /// Enforce or relax SSO-only restriction (true/false)
        #[arg(long = "sso-only", num_args = 0..=1, default_missing_value = "true", value_parser = parse_bool_flag)]
        sso_only: Option<bool>,
        /// Assign a pending SSO provider email (repeatable, format: provider:email)
        #[arg(long = "sso")]
        sso: Vec<String>,
        /// Remove a linked or pending SSO provider by provider ID or issuer (repeatable)
        #[arg(long = "remove-sso")]
        remove_sso: Vec<String>,
    },
    Delete {
        id: String,
    },
}

#[derive(Clone, Debug, Subcommand)]
pub enum Key {
    List {
        /// Show extended API key metadata
        #[arg(long)]
        full: bool,
    },
    /// The response contains the new credential. Store it before closing the terminal.
    Create {
        name: String,
        #[arg(long,default_value="read",value_parser=["read","write","admin"])]
        scope: String,
        #[arg(long,value_parser=clap::value_parser!(i64).range(1..=36500))]
        expires_in_days: Option<i64>,
    },
    Rename {
        id: String,
        name: String,
    },
    Delete {
        id: String,
    },
}

#[derive(Clone, Debug, Subcommand)]
pub enum Sso {
    /// Inspect the redacted OIDC & multi-provider SSO configuration.
    List {
        /// Include full provider catalog details
        #[arg(long)]
        full: bool,
    },
    /// Show public login options.
    Providers,
    /// Configure legacy OIDC (JSON on stdin when no provider/flags are supplied) or a named provider (google, entra, github, oidc).
    Set {
        /// Optional provider ID (google, entra, github, oidc, or custom slug)
        provider: Option<String>,
        /// Enable or disable this provider
        #[arg(long, num_args = 0..=1, default_missing_value = "true", value_parser = parse_bool_flag)]
        enabled: Option<bool>,
        /// Allow or block new sign-ins for this provider
        #[arg(long = "allow-new-signins", num_args = 0..=1, default_missing_value = "true", value_parser = parse_bool_flag)]
        allow_new_signins: Option<bool>,
        /// Display name shown on the sign-in button
        #[arg(long)]
        name: Option<String>,
        /// Import Google OAuth JSON client credentials file (validates callback URL)
        #[arg(long)]
        credentials: Option<PathBuf>,
        /// OAuth / OIDC client ID
        #[arg(long = "client-id")]
        client_id: Option<String>,
        /// Read OAuth / OIDC client secret from stdin (avoids exposing secret in argv)
        #[arg(long = "client-secret-stdin")]
        client_secret_stdin: bool,
        /// Clear the stored client secret
        #[arg(long = "clear-client-secret")]
        clear_client_secret: bool,
        /// Callback redirect URI override
        #[arg(long = "redirect-uri")]
        redirect_uri: Option<String>,
        /// Microsoft Entra tenant ID (common, organizations, consumers, or directory GUID/domain)
        #[arg(long)]
        tenant: Option<String>,
        /// OIDC issuer URL (or GitHub Enterprise base URL)
        #[arg(long)]
        issuer: Option<String>,
        /// Optional GitHub API base URL override
        #[arg(long = "api-base-url")]
        api_base_url: Option<String>,
        /// Space-separated OAuth/OIDC scopes
        #[arg(long)]
        scopes: Option<String>,
        /// Require a verified email address from the provider
        #[arg(long = "require-verified-email", num_args = 0..=1, default_missing_value = "true", value_parser = parse_bool_flag)]
        require_verified_email: Option<bool>,
        /// Auto-provision new SSO users on first sign-in
        #[arg(long = "auto-provision", num_args = 0..=1, default_missing_value = "true", value_parser = parse_bool_flag)]
        auto_provision: Option<bool>,
        /// Default role assigned to newly provisioned users
        #[arg(long = "default-role", value_parser=["viewer","operator","admin"])]
        default_role: Option<String>,
    },
    /// Detach a linked SSO identity from a user account (respects last-login-method protection).
    Unlink {
        /// Provider ID or issuer URL to detach (e.g. google, entra, github, oidc)
        provider: String,
        /// Target user ID (administrative unlink using an admin API key)
        #[arg(long = "user")]
        user: Option<String>,
    },
}

fn read_input() -> Result<String> {
    use std::io::{stdin, IsTerminal, Read};
    ensure!(
        !stdin().is_terminal(),
        "Pipe the value on stdin to avoid terminal echo"
    );
    let mut input = String::new();
    stdin().take(65537).read_to_string(&mut input)?;
    ensure!(input.len() <= 65536, "Input exceeds 64 KiB");
    Ok(input.trim_end_matches(['\r', '\n']).to_owned())
}

async fn request(
    client: &HelmCtlClient,
    method: Method,
    tail: &[&str],
    body: Option<Value>,
) -> Result<CtlOutput> {
    let mut path = vec!["api", "v1", "auth"];
    path.extend_from_slice(tail);
    let json = client.request_json(method, &path, &[], body).await?;
    Ok(CtlOutput {
        human: serde_json::to_string_pretty(&json)?,
        json,
    })
}

pub async fn user(c: &HelmCtlClient, cmd: User) -> Result<CtlOutput> {
    match cmd {
        User::List { full: _ } => request(c, Method::GET, &["users"], None).await,
        User::Get {
            id,
            keys,
            full: _,
        } => {
            let mut out = request(c, Method::GET, &["users", &id], None).await?;
            if !keys.is_empty() {
                if let Some(obj) = out.json.as_object() {
                    let mut filtered = Map::new();
                    for k in &keys {
                        let key = k.trim();
                        if let Some(v) = obj.get(key) {
                            filtered.insert(key.to_string(), v.clone());
                        }
                    }
                    out.json = Value::Object(filtered);
                    out.human = serde_json::to_string_pretty(&out.json)?;
                }
            }
            Ok(out)
        }
        User::Create {
            username,
            role,
            no_password_login,
            sso_only,
            sso,
        } => {
            let mut sso_assignments = Vec::new();
            for item in &sso {
                let (provider_id, email) = parse_sso_assignment(item)?;
                sso_assignments.push(json!({ "providerId": provider_id, "email": email }));
            }
            let want_password = !no_password_login && !sso_only;
            let mut payload = json!({
                "username": username,
                "role": role,
                "passwordLoginEnabled": want_password,
                "ssoOnly": sso_only,
            });
            if !sso_assignments.is_empty() {
                payload["ssoAssignments"] = Value::Array(sso_assignments);
            }
            if want_password {
                payload["password"] = json!(read_input()?);
            }
            request(c, Method::POST, &["users"], Some(payload)).await
        }
        User::SetRole {
            id,
            role,
            role_flag,
            admin,
        } => {
            let resolved = if admin {
                "admin".to_string()
            } else if let Some(r) = role.or(role_flag) {
                r
            } else {
                return Err(anyhow!(
                    "Specify a role (viewer, operator, or admin) or pass --admin"
                ));
            };
            request(
                c,
                Method::PATCH,
                &["users", &id],
                Some(json!({"role": resolved})),
            )
            .await
        }
        User::ResetPassword {
            id,
            from_stdin,
            no_require_change,
        } => {
            let mut body = json!({ "requireChange": !no_require_change });
            if from_stdin {
                body["password"] = json!(read_input()?);
            }
            request(c, Method::POST, &["users", &id, "reset-password"], Some(body)).await
        }
        User::Passwd { username } => {
            let raw = read_input()?;
            let (current_password, new_password) = if raw.trim_start().starts_with('{') {
                let parsed: Value = serde_json::from_str(&raw).context(
                    "Expected JSON {\"currentPassword\":\"...\",\"newPassword\":\"...\"}",
                )?;
                let curr = parsed
                    .get("currentPassword")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("Missing currentPassword in JSON input"))?
                    .to_string();
                let next = parsed
                    .get("newPassword")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("Missing newPassword in JSON input"))?
                    .to_string();
                (curr, next)
            } else {
                let mut lines = raw.lines();
                let curr = lines
                    .next()
                    .ok_or_else(|| {
                        anyhow!(
                            "Pipe currentPassword and newPassword on two lines (or JSON) via stdin"
                        )
                    })?
                    .to_string();
                let next = lines
                    .next()
                    .ok_or_else(|| {
                        anyhow!(
                            "Pipe currentPassword and newPassword on two lines (or JSON) via stdin"
                        )
                    })?
                    .to_string();
                (curr, next)
            };

            let base = c.base_url().as_str().trim_end_matches('/');
            let origin = c.base_url().origin().ascii_serialization();
            let login_resp = c
                .http_client()
                .post(format!("{base}/api/v1/auth/login"))
                .header("Origin", &origin)
                .json(&json!({ "username": username, "password": current_password }))
                .send()
                .await
                .context("Login request failed")?;
            let login_status = login_resp.status();
            let cookie = login_resp
                .headers()
                .get_all(reqwest::header::SET_COOKIE)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .filter_map(|s| s.split(';').next())
                .find(|kv| kv.trim_start().starts_with("helm_session="))
                .map(|s| s.trim().to_string());
            let login_text = login_resp.text().await.unwrap_or_default();
            ensure!(
                login_status.is_success(),
                "Login failed (HTTP {}): {}",
                login_status.as_u16(),
                login_text.trim()
            );
            let session_cookie =
                cookie.ok_or_else(|| anyhow!("Server did not return a session cookie on login"))?;

            let change_resp = c
                .http_client()
                .post(format!("{base}/api/v1/auth/change-password"))
                .header("Origin", &origin)
                .header(reqwest::header::COOKIE, &session_cookie)
                .json(&json!({
                    "currentPassword": current_password,
                    "newPassword": new_password
                }))
                .send()
                .await
                .context("Password change request failed")?;
            let change_status = change_resp.status();
            let change_text = change_resp.text().await.unwrap_or_default();
            let _ = c
                .http_client()
                .post(format!("{base}/api/v1/auth/logout"))
                .header("Origin", &origin)
                .header(reqwest::header::COOKIE, &session_cookie)
                .send()
                .await;
            ensure!(
                change_status.is_success(),
                "Password change failed (HTTP {}): {}",
                change_status.as_u16(),
                change_text.trim()
            );
            let parsed: Value =
                serde_json::from_str(&change_text).unwrap_or_else(|_| json!({ "ok": true }));
            Ok(CtlOutput {
                human: format!("Password updated for {username}"),
                json: parsed,
            })
        }
        User::LoginMethods {
            id,
            no_password_login,
            enable_password_login,
            sso_only,
            sso,
            remove_sso,
        } => {
            let has_mutation = no_password_login
                || enable_password_login
                || sso_only.is_some()
                || !sso.is_empty()
                || !remove_sso.is_empty();
            if !has_mutation {
                return request(c, Method::GET, &["users", &id, "login-methods"], None).await;
            }
            let mut body = Map::new();
            if no_password_login {
                body.insert("passwordLoginEnabled".into(), json!(false));
            } else if enable_password_login {
                body.insert("passwordLoginEnabled".into(), json!(true));
                body.insert("newPassword".into(), json!(read_input()?));
            }
            if let Some(v) = sso_only {
                body.insert("ssoOnly".into(), json!(v));
            }
            if !sso.is_empty() {
                let mut assigns = Vec::new();
                for item in &sso {
                    let (provider_id, email) = parse_sso_assignment(item)?;
                    assigns.push(json!({ "providerId": provider_id, "email": email }));
                }
                body.insert("assignProviders".into(), Value::Array(assigns));
            }
            if !remove_sso.is_empty() {
                body.insert("removeProviders".into(), json!(remove_sso));
            }
            request(
                c,
                Method::PUT,
                &["users", &id, "login-methods"],
                Some(Value::Object(body)),
            )
            .await
        }
        User::Delete { id } => request(c, Method::DELETE, &["users", &id], None).await,
    }
}

pub async fn key(c: &HelmCtlClient, cmd: Key) -> Result<CtlOutput> {
    match cmd {
        Key::List { full: _ } => request(c, Method::GET, &["api-keys"], None).await,
        Key::Create {
            name,
            scope,
            expires_in_days,
        } => {
            request(
                c,
                Method::POST,
                &["api-keys"],
                Some(json!({"name":name,"scope":scope,"expiresInDays":expires_in_days})),
            )
            .await
        }
        Key::Rename { id, name } => {
            request(
                c,
                Method::PATCH,
                &["api-keys", &id],
                Some(json!({"name":name})),
            )
            .await
        }
        Key::Delete { id } => request(c, Method::DELETE, &["api-keys", &id], None).await,
    }
}

pub async fn sso(c: &HelmCtlClient, cmd: Sso) -> Result<CtlOutput> {
    match cmd {
        Sso::List { full: _ } => {
            let mut oidc_cfg = request(c, Method::GET, &["oidc", "config"], None).await?.json;
            let providers = request(c, Method::GET, &["sso", "providers"], None)
                .await?
                .json;
            if let Some(obj) = oidc_cfg.as_object_mut() {
                obj.insert("providers".into(), providers);
            }
            Ok(CtlOutput {
                human: serde_json::to_string_pretty(&oidc_cfg)?,
                json: oidc_cfg,
            })
        }
        Sso::Providers => {
            let status = request(c, Method::GET, &["status"], None).await?.json;
            let public = json!({
                "oidcEnabled": status["oidcEnabled"],
                "oidcProviderName": status["oidcProviderName"],
                "providers": status["ssoProviders"],
            });
            Ok(CtlOutput {
                human: serde_json::to_string_pretty(&public)?,
                json: public,
            })
        }
        Sso::Set {
            provider,
            enabled,
            allow_new_signins,
            name,
            credentials,
            client_id,
            client_secret_stdin,
            clear_client_secret,
            redirect_uri,
            tenant,
            issuer,
            api_base_url,
            scopes,
            require_verified_email,
            auto_provision,
            default_role,
        } => {
            let has_flags = enabled.is_some()
                || allow_new_signins.is_some()
                || name.is_some()
                || credentials.is_some()
                || client_id.is_some()
                || client_secret_stdin
                || clear_client_secret
                || redirect_uri.is_some()
                || tenant.is_some()
                || issuer.is_some()
                || api_base_url.is_some()
                || scopes.is_some()
                || require_verified_email.is_some()
                || auto_provision.is_some()
                || default_role.is_some();

            // Backwards-compatible legacy OIDC JSON-on-stdin mode when called with no args/flags.
            if provider.is_none() && !has_flags {
                return request(
                    c,
                    Method::PUT,
                    &["oidc", "config"],
                    Some(serde_json::from_str(&read_input()?)?),
                )
                .await;
            }

            let target = provider
                .unwrap_or_else(|| {
                    if credentials.is_some() {
                        "google".to_string()
                    } else if tenant.is_some() {
                        "entra".to_string()
                    } else {
                        "oidc".to_string()
                    }
                })
                .trim()
                .to_ascii_lowercase();

            if let Some(cred_path) = credentials {
                ensure!(
                    target == "google",
                    "--credentials JSON import is supported for the 'google' provider"
                );
                let raw_json = std::fs::read_to_string(&cred_path)
                    .with_context(|| format!("Read Google OAuth JSON {}", cred_path.display()))?;
                let mut import_body = json!({
                    "credentialsJson": raw_json,
                    "apply": true,
                });
                if let Some(ref redir) = redirect_uri {
                    import_body["redirectUri"] = json!(redir);
                }
                let import_out = request(
                    c,
                    Method::POST,
                    &["sso", "providers", "google", "import-json"],
                    Some(import_body),
                )
                .await?;
                // Apply any extra flags (e.g. --enabled, --allow-new-signins) if also supplied.
                let mut patch = Map::new();
                if let Some(v) = enabled {
                    patch.insert("enabled".into(), json!(v));
                }
                if let Some(v) = allow_new_signins {
                    patch.insert("allowNewSignins".into(), json!(v));
                }
                if let Some(v) = name {
                    patch.insert("displayName".into(), json!(v));
                }
                if let Some(v) = require_verified_email {
                    patch.insert("requireVerifiedEmail".into(), json!(v));
                }
                if let Some(v) = auto_provision {
                    patch.insert("autoProvisionUsers".into(), json!(v));
                }
                if let Some(v) = default_role {
                    patch.insert("defaultRole".into(), json!(v));
                }
                if !patch.is_empty() {
                    let updated = request(
                        c,
                        Method::PUT,
                        &["sso", "providers", "google"],
                        Some(Value::Object(patch)),
                    )
                    .await?;
                    let mut combined = import_out.json;
                    if let Some(obj) = combined.as_object_mut() {
                        obj.insert("provider".into(), updated.json);
                    }
                    return Ok(CtlOutput {
                        human: serde_json::to_string_pretty(&combined)?,
                        json: combined,
                    });
                }
                return Ok(import_out);
            }

            if !has_flags {
                let raw_body: Value = serde_json::from_str(&read_input()?)?;
                return request(
                    c,
                    Method::PUT,
                    &["sso", "providers", &target],
                    Some(raw_body),
                )
                .await;
            }

            let mut body = Map::new();
            if let Some(v) = enabled {
                body.insert("enabled".into(), json!(v));
            }
            if let Some(v) = allow_new_signins {
                body.insert("allowNewSignins".into(), json!(v));
            }
            if let Some(v) = name {
                body.insert("displayName".into(), json!(v));
            }
            if let Some(v) = client_id {
                body.insert("clientId".into(), json!(v));
            }
            if client_secret_stdin {
                body.insert("clientSecret".into(), json!(read_input()?));
            }
            if clear_client_secret {
                body.insert("clearClientSecret".into(), json!(true));
            }
            if let Some(v) = redirect_uri {
                body.insert("redirectUri".into(), json!(v));
            }
            if let Some(v) = tenant {
                body.insert("tenantId".into(), json!(v));
            }
            if let Some(v) = issuer {
                body.insert("issuerUrl".into(), json!(v));
            }
            if let Some(v) = api_base_url {
                body.insert("apiBaseUrl".into(), json!(v));
            }
            if let Some(v) = scopes {
                body.insert("scopes".into(), json!(v));
            }
            if let Some(v) = require_verified_email {
                body.insert("requireVerifiedEmail".into(), json!(v));
            }
            if let Some(v) = auto_provision {
                body.insert("autoProvisionUsers".into(), json!(v));
            }
            if let Some(v) = default_role {
                body.insert("defaultRole".into(), json!(v));
            }
            request(
                c,
                Method::PUT,
                &["sso", "providers", &target],
                Some(Value::Object(body)),
            )
            .await
        }
        Sso::Unlink { provider, user } => {
            let uid = user.ok_or_else(|| {
                anyhow!("Specify --user <USER_ID> to detach an SSO provider from an account")
            })?;
            request(c, Method::DELETE, &["users", &uid, "sso", &provider], None).await
        }
    }
}
