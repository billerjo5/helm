use super::*;
use helm_media::cache::{cache_identity, discard_cache_entry};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Entry {
    path: PathBuf,
    libraries: Vec<String>,
    bytes: u64,
    modified_at: String,
    protected: Option<String>,
    token: Option<String>,
    #[serde(skip)]
    identity: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Cleanup {
    tokens: Vec<String>,
}

fn owner(name: &str) -> Option<&str> {
    let body = name.strip_prefix("helm-")?;
    let body = body
        .strip_prefix("relay-")
        .or_else(|| body.strip_prefix("srv-"))
        .unwrap_or(body);
    let id = body.get(..36)?;
    if uuid::Uuid::parse_str(id).ok()?.to_string() != id {
        return None;
    }
    let tail = &body[36..];
    let (label, ext) = tail
        .strip_suffix(".part")
        .unwrap_or(tail)
        .rsplit_once('.')?;
    if (!label.is_empty()
        && (!label.starts_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')))
        || ext.is_empty()
        || ext.len() > 10
        || !ext.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return None;
    }
    Some(id)
}

async fn inventory(state: &AppState) -> Result<Vec<Entry>, ApiError> {
    let libs = state.db.list_libraries().await?;
    let mut entries = tokio::task::spawn_blocking(move || -> std::io::Result<Vec<Entry>> {
        let mut roots = BTreeMap::<PathBuf, Vec<String>>::new();
        let mut protected = Vec::new();
        let mut unresolved = false;
        for lib in &libs {
            match std::fs::canonicalize(&lib.cache_dir) {
                Ok(root) => roots.entry(root).or_default().push(lib.name.clone()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            for path in lib
                .source_paths
                .iter()
                .chain(&lib.output_dir)
                .chain(&lib.quarantine_dir)
            {
                match std::fs::canonicalize(path) {
                    Ok(p) => protected.push(p),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => unresolved = true,
                }
            }
        }
        let mut entries = Vec::new();
        for (dir, libraries) in roots {
            let overlap = unresolved || protected.iter().any(|p| dir.starts_with(p));
            for item in std::fs::read_dir(&dir)? {
                let item = item?;
                let path = item.path();
                let meta = match item.metadata() {
                    Ok(m) if !m.is_dir() => m,
                    Ok(_) => continue,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e),
                };
                let identity = cache_identity(&meta);
                let name = item.file_name();
                let name = name.to_str().unwrap_or_default();
                let modified = meta.modified()?;
                let reason = match owner(name) {
                    _ if identity.is_none() => Some("Linked or unsupported entry"),
                    _ if overlap => Some("Media root overlap or inaccessible root"),
                    None => Some("Unrecognized file"),
                    _ if modified.elapsed().unwrap_or_default().as_secs() < 86400 => {
                        Some("Less than 24 hours old")
                    }
                    _ => None,
                };
                let token = reason
                    .is_none()
                    .then(|| hex::encode(Sha256::digest(format!("{:?}|{:?}", path, identity))));
                entries.push(Entry {
                    path,
                    libraries: libraries.clone(),
                    bytes: meta.len(),
                    modified_at: chrono::DateTime::<Utc>::from(modified).to_rfc3339(),
                    protected: reason.map(str::to_owned),
                    token,
                    identity,
                });
            }
        }
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(entries)
    })
    .await
    .map_err(anyhow::Error::from)?
    .map_err(ApiError::from)?;
    // Read ownership after filesystem traversal so newly created jobs cannot
    // slip through a stale snapshot while a slow cache is being listed.
    let (reserved, active) = state.db.cache_reservations().await?;
    for entry in &mut entries {
        let name = entry
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        if reserved.contains(&name.to_lowercase()) {
            entry.protected = Some("Staged, indexed or reserved".into());
        } else if owner(name).is_some_and(|id| active.contains(id)) {
            entry.protected = Some("Active job".into());
        }
        if entry.protected.is_some() {
            entry.token = None;
        }
    }
    Ok(entries)
}

pub(super) async fn list(State(state): State<AppState>) -> ApiResult<Vec<Entry>> {
    Ok(Json(inventory(&state).await?))
}

pub(super) async fn clean(
    State(state): State<AppState>,
    Json(req): Json<Cleanup>,
) -> ApiResult<serde_json::Value> {
    let tokens: HashSet<_> = req.tokens.into_iter().collect();
    if tokens.is_empty() || tokens.len() > 1000 {
        return Err(ApiError::bad_request("Select 1 to 1000 cache entries"));
    }
    let selected: Vec<_> = inventory(&state)
        .await?
        .into_iter()
        .filter(|e| e.token.as_ref().is_some_and(|t| tokens.contains(t)))
        .collect();
    if selected.len() != tokens.len() {
        return Err(ApiError::conflict(
            "Cache selection changed. Refresh before deleting.",
        ));
    }
    let results = tokio::task::spawn_blocking(move || {
        selected
            .into_iter()
            .map(|e| {
                match discard_cache_entry(&e.path, e.identity.as_deref().unwrap_or_default()) {
                    Ok(()) => json!({"path":e.path,"ok":true,"bytes":e.bytes}),
                    Err(err) => json!({"path":e.path,"ok":false,"error":format!("{err:#}")}),
                }
            })
            .collect::<Vec<_>>()
    })
    .await
    .map_err(anyhow::Error::from)?;
    Ok(Json(
        json!({"removed":results.iter().filter(|r|r["ok"]==true).count(),"results":results}),
    ))
}
