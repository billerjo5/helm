use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{sqlite::SqliteConnectOptions, ConnectOptions, Connection};
use std::{
    io::{Cursor, Read},
    path::PathBuf,
    time::Duration,
};

const SOURCE_LIMIT: usize = 32 * 1024 * 1024;
const DB_LIMIT: u64 = 256 * 1024 * 1024;
const MAX_RECORDS: usize = 512;

#[derive(Deserialize)]
#[serde(tag = "source", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Source {
    Local,
    Upload { data: String },
    Server,
}

#[derive(Deserialize)]
pub(super) struct Catalog {
    #[serde(alias = "LibrarySettingsJSONDB", alias = "librarysettingsjsondb")]
    pub libraries: Vec<Value>,
    #[serde(default, alias = "FlowsJSONDB", alias = "flowsjsondb")]
    pub flows: Vec<Value>,
}

pub(super) fn latest_backup() -> Option<PathBuf> {
    let roots = match std::env::var_os("HELM_TDARR_BACKUPS") {
        Some(path) => vec![PathBuf::from(path)],
        None => {
            let mut paths = vec![
                PathBuf::from("/tdarr/Backups"),
                PathBuf::from("/app/server/Tdarr/Backups"),
            ];
            if let Some(home) = std::env::var_os("HOME") {
                paths.push(PathBuf::from(home).join("docker/tdarr/server/Tdarr/Backups"));
            }
            paths
        }
    };
    roots.into_iter().find_map(|root| {
        std::fs::read_dir(root)
            .ok()?
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name();
                let name = name.to_str()?;
                if !name.starts_with("Backup-version-")
                    || !name.ends_with(".zip")
                    || !entry.file_type().ok()?.is_file()
                {
                    return None;
                }
                Some((entry.metadata().ok()?.modified().ok()?, entry.path()))
            })
            .max()
            .map(|(_, path)| path)
    })
}

fn extract_db(bytes: Vec<u8>) -> Result<tempfile::NamedTempFile> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes))?;
    // Never extract archive paths, plugins, credentials or accompanying scripts.
    let mut file = zip.by_name("DB2/SQL/database.db")?;
    ensure!(
        file.is_file() && file.size() <= DB_LIMIT,
        "Unsupported database size"
    );
    let mut temp = tempfile::NamedTempFile::new()?;
    let copied = std::io::copy(&mut (&mut file).take(DB_LIMIT + 1), temp.as_file_mut())?;
    ensure!(
        copied <= DB_LIMIT && copied == file.size(),
        "Invalid database size"
    );
    Ok(temp)
}

async fn read_collection(
    db: &mut sqlx::SqliteConnection,
    table: &str,
    limit: usize,
) -> Result<Vec<Value>> {
    // Only the two static table names below can reach the query. Reject views
    // and virtual tables. Bound individual records and the total result.
    let regular: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pragma_table_list WHERE schema='main' AND type='table' AND lower(name)=?)")
        .bind(table).fetch_one(&mut *db).await?;
    ensure!(regular, "Missing collection");
    // Check lengths before SQLx buffers strings. The temporary database is immutable.
    let size_sql = format!("SELECT count(*), coalesce(sum(bytes),0) FROM (SELECT length(CAST(json_data AS BLOB)) AS bytes FROM main.{table} LIMIT {})", MAX_RECORDS + 1);
    let (count, bytes): (i64, i64) = sqlx::query_as(&size_sql).fetch_one(&mut *db).await?;
    ensure!(
        count <= MAX_RECORDS as i64 && bytes <= limit as i64,
        "Collection too large"
    );
    let sql = format!(
        "SELECT json_data FROM main.{table} LIMIT {}",
        MAX_RECORDS + 1
    );
    let mut rows = sqlx::query_scalar::<_, String>(&sql).fetch(&mut *db);
    let mut result = Vec::new();
    let mut remaining = limit;
    use futures_util::TryStreamExt;
    while let Some(row) = rows.try_next().await? {
        ensure!(
            row.len() <= remaining && result.len() < MAX_RECORDS,
            "Collection too large"
        );
        remaining -= row.len();
        result.push(serde_json::from_str(&row)?);
    }
    Ok(result)
}

async fn from_backup(bytes: Vec<u8>) -> Result<Catalog> {
    let temp = tokio::task::spawn_blocking(move || extract_db(bytes)).await??;
    let mut db = SqliteConnectOptions::new()
        .filename(temp.path())
        .read_only(true)
        .immutable(true)
        .pragma("trusted_schema", "OFF")
        .pragma("query_only", "ON")
        .connect()
        .await?;
    let libraries = read_collection(&mut db, "librarysettingsjsondb", SOURCE_LIMIT).await?;
    let flows = read_collection(&mut db, "flowsjsondb", SOURCE_LIMIT).await?;
    db.close().await?;
    Ok(Catalog { libraries, flows })
}

async fn remote_collection(
    client: &reqwest::Client,
    url: &url::Url,
    collection: &str,
    key: Option<&str>,
) -> Result<Vec<Value>> {
    let mut req = client
        .post(url.clone())
        .json(&json!({"data":{"collection":collection,"mode":"getAll"}}));
    if let Some(key) = key {
        req = req.header("x-api-key", key);
    }
    let mut resp = req.send().await?.error_for_status()?;
    ensure!(resp.status().is_success(), "Unexpected response");
    let mut data = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        ensure!(
            data.len() + chunk.len() <= SOURCE_LIMIT,
            "Response too large"
        );
        data.extend_from_slice(&chunk);
    }
    let mut value: Value = serde_json::from_slice(&data)?;
    if let Some(items) = value.get_mut("data") {
        value = items.take();
    }
    Ok(serde_json::from_value(value)?)
}

async fn server() -> Result<Catalog> {
    // An administrator configures the destination outside the request. Do not
    // forward a configured API key to a redirect or accept browser-supplied URLs.
    let base = std::env::var("HELM_TDARR_URL")?;
    let url = url::Url::parse(&format!("{}/api/v2/cruddb", base.trim_end_matches('/')))?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "Invalid server"
    );
    let key = std::env::var("HELM_TDARR_API_KEY").ok();
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()?;
    let libraries =
        remote_collection(&client, &url, "LibrarySettingsJSONDB", key.as_deref()).await?;
    let flows = remote_collection(&client, &url, "FlowsJSONDB", key.as_deref()).await?;
    Ok(Catalog { libraries, flows })
}

pub(super) async fn load(input: Source) -> Result<Catalog> {
    let catalog = match input {
        Source::Server => server().await?,
        input => {
            let bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
                let bytes = match input {
                    Source::Local => {
                        let mut bytes = Vec::new();
                        std::fs::File::open(latest_backup().context("No backup")?)?
                            .take((SOURCE_LIMIT + 1) as u64)
                            .read_to_end(&mut bytes)?;
                        bytes
                    }
                    Source::Upload { data } => STANDARD.decode(data)?,
                    Source::Server => unreachable!(),
                };
                ensure!(bytes.len() <= SOURCE_LIMIT, "Backup too large");
                Ok(bytes)
            })
            .await??;
            if bytes.starts_with(b"PK") {
                from_backup(bytes).await?
            } else {
                serde_json::from_slice(&bytes)?
            }
        }
    };
    ensure!(
        (1..=MAX_RECORDS).contains(&catalog.libraries.len()) && catalog.flows.len() <= MAX_RECORDS,
        "Invalid collection count"
    );
    Ok(catalog)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderMap;
    use axum::{routing::post, Json, Router};

    #[tokio::test]
    async fn collection_size_limits_count_bytes_before_decode() -> Result<()> {
        let mut db = SqliteConnectOptions::new()
            .in_memory(true)
            .connect()
            .await?;
        sqlx::query("CREATE TABLE flowsjsondb(json_data TEXT)")
            .execute(&mut db)
            .await?;
        sqlx::query("INSERT INTO flowsjsondb VALUES(?), (?)")
            .bind("\"é\"")
            .bind("{}")
            .execute(&mut db)
            .await?;
        for limit in [3, 5] {
            let error = read_collection(&mut db, "flowsjsondb", limit)
                .await
                .unwrap_err();
            assert_eq!(error.to_string(), "Collection too large");
        }
        assert_eq!(read_collection(&mut db, "flowsjsondb", 6).await?.len(), 2);
        Ok(())
    }

    #[tokio::test]
    async fn server_requests_only_the_two_read_operations() -> Result<()> {
        let app = Router::new().route(
            "/api/v2/cruddb",
            post(
                |headers: HeaderMap, Json(payload): Json<Value>| async move {
                    assert_eq!(headers.get("x-api-key").unwrap(), "test-key");
                    let name = payload["data"]["collection"].as_str().unwrap();
                    assert_eq!(payload, json!({"data":{"collection":name,"mode":"getAll"}}));
                    match name {
                        "LibrarySettingsJSONDB" => Json(json!([{"_id":"L"}])),
                        "FlowsJSONDB" => Json(json!({"data":[{"_id":"F"}]})),
                        _ => panic!("unexpected collection"),
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = url::Url::parse(&format!("http://{}/api/v2/cruddb", listener.local_addr()?))?;
        let handle = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::new();
        for (collection, id) in [("LibrarySettingsJSONDB", "L"), ("FlowsJSONDB", "F")] {
            assert_eq!(
                remote_collection(&client, &url, collection, Some("test-key")).await?[0]["_id"],
                id
            );
        }
        handle.abort();
        Ok(())
    }
}
