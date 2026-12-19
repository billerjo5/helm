use crate::ctl::{CtlOutput, HelmCtlClient};
use anyhow::{ensure, Result};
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
