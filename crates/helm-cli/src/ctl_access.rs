use crate::ctl::{CtlOutput, HelmCtlClient};
use anyhow::{anyhow, ensure, Context, Result};
use clap::Subcommand;
use reqwest::Method;
use serde_json::{json, Value};

#[derive(Clone, Debug, Subcommand)]
pub enum User {
    List,
    Get {
        id: String,
    },
    /// Read the new password from a pipe. The default role is viewer.
    Create {
        username: String,
        #[arg(long,default_value="viewer",value_parser=["viewer","operator","admin"])]
        role: String,
    },
    /// Changing the role revokes all sessions for this account.
    SetRole {
        id: String,
        #[arg(value_parser=["viewer","operator","admin"])]
        role: String,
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
    LoginMethods {
        id: String,
    },
    Delete {
        id: String,
    },
}

#[derive(Clone, Debug, Subcommand)]
pub enum Key {
    List,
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
    /// Inspect the redacted OIDC configuration.
    List,
    /// Show public login options.
    Providers,
    /// Replace OIDC settings from a JSON object on stdin.
    Set,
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
        User::List => request(c, Method::GET, &["users"], None).await,
        User::Get { id } => request(c, Method::GET, &["users", &id], None).await,
        User::Create { username, role } => {
            request(
                c,
                Method::POST,
                &["users"],
                Some(json!({"username":username,"role":role,"password":read_input()?})),
            )
            .await
        }
        User::SetRole { id, role } => {
            request(
                c,
                Method::PATCH,
                &["users", &id],
                Some(json!({"role":role})),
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
                let parsed: Value = serde_json::from_str(&raw)
                    .context("Expected JSON {\"currentPassword\":\"...\",\"newPassword\":\"...\"}")?;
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
            // Always clean up the temporary CLI session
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
        User::LoginMethods { id } => {
            request(c, Method::GET, &["users", &id, "login-methods"], None).await
        }
        User::Delete { id } => request(c, Method::DELETE, &["users", &id], None).await,
    }
}
pub async fn key(c: &HelmCtlClient, cmd: Key) -> Result<CtlOutput> {
    match cmd {
        Key::List => request(c, Method::GET, &["api-keys"], None).await,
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
        Sso::List => request(c, Method::GET, &["oidc", "config"], None).await,
        Sso::Providers => {
            let status = request(c, Method::GET, &["status"], None).await?.json;
            let public = json!({"oidcEnabled":status["oidcEnabled"],"oidcProviderName":status["oidcProviderName"]});
            Ok(CtlOutput {
                human: serde_json::to_string_pretty(&public)?,
                json: public,
            })
        }
        Sso::Set => {
            request(
                c,
                Method::PUT,
                &["oidc", "config"],
                Some(serde_json::from_str(&read_input()?)?),
            )
            .await
        }
    }
}
