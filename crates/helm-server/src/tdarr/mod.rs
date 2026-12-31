//! Admin-only, read-only source discovery and two-step configuration import.
//! Only translated settings live past preview. Never store the uploaded archive.
mod mapping;
mod source;
#[cfg(test)]
mod tests;

use crate::{validate_library_settings, ApiError, ApiResult, AppState};
use axum::{
    extract::{DefaultBodyLimit, State},
    routing::{get, post},
    Extension, Json, Router,
};
use helm_core::{CreateLibraryRequest, HealthCheckMode, TranscodeProfile};
use helm_db::ImportBatch;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;
use uuid::Uuid;

struct Plan {
    created: Instant,
    entries: HashMap<String, mapping::Mapped>,
}

type Plans = Arc<Mutex<HashMap<String, Plan>>>;
const TTL: Duration = Duration::from_secs(900);

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/tdarr/status", get(status))
        .route(
            "/tdarr/preview",
            post(preview).layer(DefaultBodyLimit::max(45 * 1024 * 1024)),
        )
        .route("/tdarr/apply", post(apply))
        .route("/tdarr/undo", post(undo))
        .layer(Extension(Plans::default()))
}

async fn status(State(state): State<AppState>) -> ApiResult<Value> {
    let local = tokio::task::spawn_blocking(|| source::latest_backup().is_some())
        .await
        .unwrap_or(false);
    Ok(Json(
        json!({"available":true,"local":local,"batches":state.db.tdarr_batches().await?}),
    ))
}

async fn preview(
    State(state): State<AppState>,
    Extension(plans): Extension<Plans>,
    Json(input): Json<source::Source>,
) -> ApiResult<Value> {
    let message = match &input {
        source::Source::Local => "No readable Tdarr backup found. Check HELM_TDARR_BACKUPS or upload a ZIP.",
        source::Source::Upload{..} => "Unsupported, empty or oversized Tdarr archive. Use a ZIP containing DB2/SQL/database.db or library JSON (32 MiB maximum).",
        source::Source::Server => "Could not read the configured Tdarr server. Check HELM_TDARR_URL, the API key and access to both collections.",
    };
    let catalog = source::load(input)
        .await
        .map_err(|_| ApiError::bad_request(message))?;
    let existing: HashSet<_> = state.db.tdarr_imported_ids().await?.into_iter().collect();
    let mut entries = HashMap::new();
    let mut items = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    for raw in catalog.libraries {
        let id = raw
            .get("_id")
            .or_else(|| raw.get("id"))
            .and_then(Value::as_str)
            .filter(|v| !v.trim().is_empty() && v.len() <= 256 && !v.contains(char::is_control))
            .ok_or_else(|| ApiError::bad_request("Each Tdarr library needs a stable ID."))?
            .to_owned();
        let mut mapped =
            mapping::map_library(&raw, &catalog.flows).map_err(ApiError::bad_request)?;
        if mapped.request.name.is_empty() {
            mapped.request.name = format!("Imported Tdarr library {}", items.len() + 1);
        }
        let req = &mapped.request;
        let mut warnings = mapped.warnings.clone();
        for path in req
            .source_paths
            .iter()
            .chain([&req.cache_dir])
            .chain(&req.output_dir)
        {
            if !Path::new(path).is_absolute()
                || !tokio::time::timeout_at(deadline, tokio::fs::metadata(path))
                    .await
                    .is_ok_and(|r| r.is_ok_and(|m| m.is_dir()))
            {
                warnings.push(format!(
                    "Map {path} to an existing directory on this Helm server."
                ));
            }
        }
        items.push(json!({"id":id,"name":req.name,"sourcePaths":req.source_paths,"cacheDir":req.cache_dir,
            "outputDir":req.output_dir,"requiresOutput":mapped.requires_output,
            "healthChecks":req.health_check_mode != HealthCheckMode::Off && mapped.blockers.is_empty(),"warnings":warnings,"blockers":mapped.blockers,
            "processing":req.transcode_profile.enabled && mapped.blockers.is_empty(),"duplicate":existing.contains(&id)}));
        if entries.insert(id, mapped).is_some() {
            return Err(ApiError::bad_request(
                "Duplicate Tdarr library IDs in source.",
            ));
        }
    }
    let token = Uuid::new_v4().to_string();
    let mut plans = plans.lock().await;
    plans.retain(|_, plan| plan.created.elapsed() < TTL);
    if plans.len() >= 16 {
        let oldest = plans
            .iter()
            .min_by_key(|(_, p)| p.created)
            .unwrap()
            .0
            .clone();
        plans.remove(&oldest);
    }
    plans.insert(
        token.clone(),
        Plan {
            created: Instant::now(),
            entries,
        },
    );
    Ok(Json(
        json!({"token":token,"items":items,"flowCount":catalog.flows.len()}),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Selection {
    id: String,
    source_paths: Vec<String>,
    cache_dir: String,
    output_dir: Option<String>,
    #[serde(default)]
    settings_only: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Apply {
    token: String,
    items: Vec<Selection>,
}

async fn directory(raw: &str) -> Result<PathBuf, ApiError> {
    let path = Path::new(raw);
    let error = || {
        ApiError::bad_request(format!(
            "Map {raw} to an existing absolute directory accessible to Helm."
        ))
    };
    if !path.is_absolute() || raw.trim() != raw {
        return Err(error());
    }
    let canonical = tokio::fs::canonicalize(path).await.map_err(|_| error())?;
    if canonical.parent().is_none() {
        return Err(ApiError::bad_request(
            "Choose a directory below the filesystem root.",
        ));
    }
    let mut entries = tokio::fs::read_dir(&canonical).await.map_err(|_| error())?;
    entries.next_entry().await.map_err(|_| error())?;
    Ok(canonical)
}

fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

async fn validate_paths(
    req: &CreateLibraryRequest,
    sources: &mut Vec<PathBuf>,
    destinations: &mut Vec<PathBuf>,
) -> Result<(), ApiError> {
    if req.source_paths.is_empty() || req.source_paths.len() > 32 {
        return Err(ApiError::bad_request(
            "Choose between 1 and 32 sources per library.",
        ));
    }
    for raw in &req.source_paths {
        let src = directory(raw).await?;
        if sources
            .iter()
            .chain(destinations.iter())
            .any(|p| overlaps(p, &src))
        {
            return Err(ApiError::conflict(
                "A selected source overlaps another library path. Check your mappings.",
            ));
        }
        sources.push(src);
    }
    let cache = directory(&req.cache_dir).await?;
    let output = match &req.output_dir {
        Some(path) => Some(directory(path).await?),
        None => None,
    };
    if output.as_ref().is_some_and(|out| overlaps(out, &cache)) {
        return Err(ApiError::bad_request(
            "Separate the cache and output directories.",
        ));
    }
    for dest in [Some(cache), output].into_iter().flatten() {
        if sources.iter().any(|src| overlaps(src, &dest)) {
            return Err(ApiError::bad_request(
                "Cache and output paths cannot overlap source directories.",
            ));
        }
        destinations.push(dest);
    }
    Ok(())
}

// The scanner matches exclusions against full paths. Never keep a rooted
// exclusion on the old mount after a source change.
fn remap_exclusions(req: &mut CreateLibraryRequest, roots: &[String]) -> Result<(), ApiError> {
    if req.source_paths == roots {
        return Ok(());
    }
    for pattern in &mut req.exclude_patterns {
        // The exported paths can come from a Windows server, even on Linux.
        // Match whole components case-insensitively, as the scanner does.
        let normalized = pattern.replace('\\', "/");
        let folded = normalized.to_ascii_lowercase();
        let Some(relative) = req.source_paths.iter().find_map(|root| {
            let root = root.replace('\\', "/").to_ascii_lowercase();
            let root = root.trim_end_matches('/');
            let suffix = folded.strip_prefix(root)?;
            (suffix.is_empty() || suffix.starts_with('/'))
                .then(|| normalized[root.len()..].trim_start_matches('/'))
        }) else {
            continue;
        };
        if req.source_paths.len() != 1 || roots.len() != 1 {
            return Err(ApiError::bad_request("Cannot remap absolute folder exclusions across multiple sources. Keep the original sources or import a corrected configuration."));
        }
        *pattern = if relative.is_empty() {
            roots[0].clone()
        } else {
            Path::new(&roots[0])
                .join(relative)
                .to_string_lossy()
                .into_owned()
        };
    }
    Ok(())
}

async fn apply(
    State(state): State<AppState>,
    Extension(plans): Extension<Plans>,
    Json(body): Json<Apply>,
) -> ApiResult<ImportBatch> {
    if body.items.is_empty() {
        return Err(ApiError::bad_request("Choose at least one library."));
    }
    let mut selected = Vec::new();
    let mut seen = HashSet::new();
    {
        let plans = plans.lock().await;
        let plan = plans
            .get(&body.token)
            .filter(|p| p.created.elapsed() < TTL)
            .ok_or_else(|| {
                ApiError::conflict("Preview expired or already used. Preview the source again.")
            })?;
        for item in body.items {
            let mapped = plan
                .entries
                .get(&item.id)
                .filter(|_| seen.insert(item.id.clone()))
                .ok_or_else(|| ApiError::bad_request("Unknown or repeated selection."))?;
            if !mapped.blockers.is_empty() && !item.settings_only {
                return Err(ApiError::bad_request(
                    "Unsupported workflow. Explicitly choose settings only.",
                ));
            }
            let mut req = mapped.request.clone();
            if mapped.requires_output
                && item
                    .output_dir
                    .as_deref()
                    .is_none_or(|p| p.trim().is_empty())
            {
                return Err(ApiError::bad_request(
                    "Folder-to-folder conversion requires a separate output directory.",
                ));
            }
            remap_exclusions(&mut req, &item.source_paths)?;
            req.source_paths = item.source_paths;
            req.cache_dir = item.cache_dir;
            req.output_dir = item.output_dir.filter(|s| !s.is_empty());
            req.flow_id = None;
            req.paused = true;
            req.staging_mode = true;
            req.folder_watch = false;
            req.scan_on_start = false;
            req.staging_auto_expire_hours = 0;
            req.auto_quarantine_corrupted = false;
            req.quarantine_dir = None;
            if item.settings_only {
                req.transcode_profile = TranscodeProfile {
                    enabled: false,
                    ..Default::default()
                };
                req.health_check_mode = HealthCheckMode::Off;
                req.health_check_gpu = false;
                req.health_check_policy = None;
            }
            selected.push((item.id, req));
        }
    }
    // Path checks can hit network mounts. Keep them outside the scheduler lock.
    let current = state.db.list_libraries().await?;
    tokio::time::timeout(Duration::from_secs(20), async {
        let mut sources = Vec::new();
        let mut destinations = Vec::new();
        for lib in &current {
            for raw in &lib.source_paths {
                sources.push(
                    tokio::fs::canonicalize(raw)
                        .await
                        .unwrap_or_else(|_| raw.into()),
                );
            }
            for raw in [&lib.cache_dir]
                .into_iter()
                .chain(&lib.output_dir)
                .chain(&lib.quarantine_dir)
            {
                destinations.push(
                    tokio::fs::canonicalize(raw)
                        .await
                        .unwrap_or_else(|_| raw.into()),
                );
            }
        }
        for (_, req) in &mut selected {
            validate_paths(req, &mut sources, &mut destinations).await?;
            validate_library_settings(&state, req).await?;
        }
        Ok::<_, ApiError>(())
    })
    .await
    .map_err(|_| {
        ApiError::bad_request("Timed out checking library paths. Check network mounts and retry.")
    })??;
    let _guard = state.workers.lock_state().await;
    let versions = |libs: Vec<helm_core::Library>| {
        libs.into_iter()
            .map(|l| (l.id, l.updated_at))
            .collect::<HashMap<_, _>>()
    };
    if versions(current) != versions(state.db.list_libraries().await?)
        || state
            .db
            .tdarr_imported_ids()
            .await?
            .iter()
            .any(|id| seen.contains(id))
    {
        return Err(ApiError::conflict(
            "Library already imported or configuration changed. Refresh the preview.",
        ));
    }
    if !plans
        .lock()
        .await
        .remove(&body.token)
        .is_some_and(|p| p.created.elapsed() < TTL)
    {
        return Err(ApiError::conflict(
            "Preview expired or already used. Preview again.",
        ));
    }
    Ok(Json(state.db.import_tdarr(selected).await?))
}

#[derive(Deserialize)]
struct Undo {
    id: String,
}

async fn undo(State(state): State<AppState>, Json(body): Json<Undo>) -> ApiResult<ImportBatch> {
    let mut locks = Vec::new();
    for id in state.db.tdarr_batch_ids(&body.id).await? {
        locks.push(
            state
                .watchers
                .library_lock(&id)
                .await
                .try_lock_owned()
                .map_err(|_| ApiError::conflict("A library is busy. Try again after scanning."))?,
        );
    }
    let _guard = state.workers.lock_state().await;
    let batch=state.db.undo_tdarr(&body.id).await?.ok_or_else(||ApiError::conflict(
        "Undo requires an intact batch of unchanged, paused libraries with no media, jobs or automation references."))?;
    Ok(Json(batch))
}
