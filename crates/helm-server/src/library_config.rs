//! Copy only explicit policy groups. Paths, identity and paused state belong to the destination.
use super::*;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct CloneRequest {
    name: String,
    source_paths: Vec<String>,
    cache_dir: String,
    output_dir: Option<String>,
    quarantine_dir: Option<String>,
}

fn as_create(lib: Library) -> Result<CreateLibraryRequest, ApiError> {
    serde_json::from_value(json!(lib))
        .map_err(|e| ApiError::bad_request(format!("Incompatible library settings: {e}")))
}

fn check_name(name: &str, names: impl Iterator<Item = String>) -> Result<(), ApiError> {
    let key = name.trim().to_lowercase();
    if key.is_empty() {
        return Err(ApiError::bad_request("Enter a name"));
    }
    if names.into_iter().any(|n| n.trim().to_lowercase() == key) {
        return Err(ApiError::conflict(
            "Name already in use. Choose a different name.",
        ));
    }
    Ok(())
}

async fn library(state: &AppState, id: &str) -> Result<Library, ApiError> {
    state
        .db
        .get_library(id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("Library {id} not found")))
}

async fn insert_paused(
    state: &AppState,
    mut req: CreateLibraryRequest,
) -> Result<Library, ApiError> {
    req.name = req.name.trim().to_owned();
    check_name(
        &req.name,
        state.db.list_libraries().await?.into_iter().map(|l| l.name),
    )?;
    if req.source_paths.iter().any(|p| p.trim().is_empty()) {
        return Err(ApiError::bad_request("Source paths cannot be blank"));
    }
    req.paused = true;
    insert_library(state, req).await
}

pub(super) async fn clone_library(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(input): Json<CloneRequest>,
) -> ApiResult<Library> {
    let guard = state.workers.lock_state().await;
    let mut req = as_create(library(&state, &id).await?)?;
    req.name = input.name;
    req.source_paths = input.source_paths;
    req.cache_dir = input.cache_dir;
    req.output_dir = input.output_dir;
    req.quarantine_dir = input.quarantine_dir;
    let result = insert_paused(&state, req).await?;
    drop(guard);
    let _ = state.watchers.sync_watchers().await;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct CopyRequest {
    target_ids: Vec<String>,
    groups: BTreeSet<String>,
    preview_token: Option<String>,
}

fn fields(group: &str) -> Result<&'static [&'static str], ApiError> {
    Ok(match group {
        "filters" => &["containerFilter", "excludePatterns"],
        "scanner" => &[
            "folderWatch",
            "scanIntervalSecs",
            "intakeDelaySecs",
            "skipHardlinks",
            "scanOnStart",
            "scannerThreads",
        ],
        "processing" => &["transcodeProfile", "flowId"],
        "health" => &["healthCheckMode", "healthCheckGpu"],
        "staging" => &[
            "stagingMode",
            "maxStagedFiles",
            "minCacheFreeMib",
            "stagingAutoExpireHours",
            "stagingExpireAction",
            "autoQuarantineCorrupted",
        ],
        "queue" => &["priority", "queueOrder", "requiredNodeTags"],
        "schedule" => &["schedule"],
        "variables" => &["variables"],
        _ => {
            return Err(ApiError::bad_request(format!(
                "Unknown settings group {group}"
            )))
        }
    })
}

pub(super) async fn copy_settings(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(mut input): Json<CopyRequest>,
) -> ApiResult<Value> {
    input.target_ids.sort();
    if input.target_ids.is_empty()
        || input.groups.is_empty()
        || input.target_ids.contains(&id)
        || input.target_ids.windows(2).any(|ids| ids[0] == ids[1])
    {
        return Err(ApiError::bad_request(
            "Choose settings and unique destinations other than the source",
        ));
    }
    let keys = input
        .groups
        .iter()
        .map(|g| fields(g))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .flatten()
        .copied()
        .collect::<Vec<_>>();
    // Consistent ordering prevents two simultaneous copies from deadlocking.
    let mut locks = Vec::new();
    for target in &input.target_ids {
        locks.push(state.watchers.library_lock(target).await.lock_owned().await);
    }
    let guard = state.workers.lock_state().await;
    let source = json!(library(&state, &id).await?);
    let mut hash = Sha256::new();
    hash.update(json!([source, input.groups]).to_string());
    let mut changes = Vec::new();
    let mut updates = Vec::new();
    for target_id in input.target_ids {
        let target = library(&state, &target_id).await?;
        let before = json!(target);
        hash.update(before.to_string());
        let mut patch = serde_json::Map::new();
        let mut diff = Vec::new();
        for &key in &keys {
            if before[key] != source[key] {
                diff.push(json!({"field":key,"before":before[key],"after":source[key]}));
                patch.insert(key.to_owned(), source[key].clone());
            }
        }
        changes.push(json!({"id":target_id,"name":target.name,"fields":diff}));
        if !patch.is_empty() {
            let req = serde_json::from_value(Value::Object(patch))
                .map_err(|e| ApiError::bad_request(format!("Invalid settings: {e}")))?;
            validate_update(&state, &target, &req).await?;
            updates.push((target_id, req));
        }
    }
    let token = hex::encode(hash.finalize());
    let Some(expected) = input.preview_token else {
        return Ok(Json(json!({"previewToken":token,"changes":changes})));
    };
    if expected != token {
        return Err(ApiError::conflict(
            "Library settings changed. Preview again before applying.",
        ));
    }
    let count = updates.len();
    if count > 0
        && state
            .db
            .update_libraries_atomically(
                updates,
                Some(&format!("Copied settings from {}", source["name"])),
            )
            .await?
            .len()
            != count
    {
        return Err(ApiError::conflict("Destination no longer available"));
    }
    drop(guard);
    drop(locks);
    if count > 0 {
        let _ = state.watchers.sync_watchers().await;
        state.workers.notify_work();
    }
    Ok(Json(json!({"updated":count,"changes":changes})))
}

pub(super) async fn deleted(State(state): State<AppState>) -> ApiResult<Vec<ConfigRevisionRecord>> {
    Ok(Json(state.db.deleted_configurations().await?))
}

#[derive(Deserialize)]
pub(super) struct RecoveryRequest {
    name: String,
}

pub(super) async fn recover(
    State(state): State<AppState>,
    AxumPath((kind, id, rev)): AxumPath<(ConfigEntityType, String, i64)>,
    Json(input): Json<RecoveryRequest>,
) -> ApiResult<Value> {
    let guard = state.workers.lock_state().await;
    let record = state
        .db
        .get_config_revision(kind, &id, rev)
        .await?
        .ok_or_else(|| ApiError::not_found("Revision not found"))?;
    let name = input.name.trim().to_owned();
    let conflict =
        || ApiError::conflict("This configuration still exists. Restore it from its history.");
    match kind {
        ConfigEntityType::Library => {
            if state.db.get_library(&id).await?.is_some() {
                return Err(conflict());
            }
            let mut req = as_create(
                serde_json::from_value(record.snapshot)
                    .map_err(|_| ApiError::bad_request("Incompatible library revision"))?,
            )?;
            req.name = name;
            let result = insert_paused(&state, req).await?;
            drop(guard);
            let _ = state.watchers.sync_watchers().await;
            Ok(Json(json!(result)))
        }
        ConfigEntityType::Flow => {
            if state.db.get_flow(&id).await?.is_some() {
                return Err(conflict());
            }
            check_name(
                &name,
                state.db.list_flows().await?.into_iter().map(|f| f.name),
            )?;
            let flow: FlowRecord = serde_json::from_value(record.snapshot)
                .map_err(|_| ApiError::bad_request("Incompatible Flow revision"))?;
            let Json(result) = insert_flow(
                &state,
                CreateFlowRequest {
                    name,
                    description: flow.description,
                    graph: flow.graph,
                    is_template: false,
                },
            )
            .await?;
            Ok(Json(json!(result)))
        }
    }
}

#[derive(Deserialize)]
pub(super) struct PriorityBatch {
    expected: Vec<(String, String)>,
    changes: Vec<(String, i32)>,
}

pub(super) async fn update_priorities(
    State(state): State<AppState>,
    Json(batch): Json<PriorityBatch>,
) -> ApiResult<Value> {
    let guard = state.workers.lock_state().await;
    let current = state.db.list_libraries().await?;
    if !current
        .iter()
        .map(|l| (&l.id, &l.updated_at))
        .eq(batch.expected.iter().map(|(id, time)| (id, time)))
    {
        return Err(ApiError::conflict(
            "Library order or settings changed. Retry the move.",
        ));
    }
    let mut ids: HashSet<_> = current.iter().map(|l| l.id.as_str()).collect();
    let mut updates = Vec::new();
    for (id, priority) in batch.changes {
        if !ids.remove(id.as_str()) || !(-1000..=1000).contains(&priority) {
            return Err(ApiError::bad_request("Invalid or repeated priority update"));
        }
        updates.push((
            id,
            UpdateLibraryRequest {
                priority: Some(priority),
                ..Default::default()
            },
        ));
    }
    let count = updates.len();
    if state
        .db
        .update_libraries_atomically(updates, Some("Reordered libraries"))
        .await?
        .len()
        != count
    {
        return Err(ApiError::conflict("Library disappeared during reorder"));
    }
    drop(guard);
    state.workers.notify_work();
    Ok(Json(json!({"updated":count})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[tokio::test]
    async fn clone_copy_and_recover_are_isolated() {
        let dir = TempDir::new().unwrap();
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let db = Database::connect(&data_dir.join("helm.db")).await.unwrap();
        let (events_tx, _) = broadcast::channel::<LiveEvent>(64);
        let workers = WorkerManager::new(
            db.clone(),
            events_tx.clone(),
            data_dir.clone(),
            "0.1.0-test".into(),
        )
        .await
        .unwrap();
        let watchers = FolderWatchManager::new(
            db.clone(),
            events_tx.clone(),
            Arc::new(|| {}),
            workers.clone(),
        );
        let state = AppState {
            db: db.clone(),
            workers: workers.clone(),
            watchers,
            events: events_tx,
            data_dir: data_dir.clone(),
            web_dir: None,
            started_at: Instant::now(),
            version: "0.1.0-test".into(),
            login_limiter: auth::LoginRateLimiter::default(),
            backups: BackupCoordinator::default(),
            oidc_states: oidc::OidcStateStore::default(),
            auth_runtime: crate::auth::AuthRuntime::default(),
            runtime: crate::runtime::RuntimeContext::for_tests(&data_dir),
        };

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server =
            tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
        let root = format!("http://{addr}/api/v1");
        let c = reqwest::Client::new();
        let path = |name: &str| {
            let p = dir.path().join(name);
            std::fs::create_dir_all(&p).unwrap();
            p
        };
        let media = path("a").join("original.mkv");
        std::fs::write(&media, b"untouched").unwrap();
        let mut ids = Vec::new();
        for name in ["a", "b", "c"] {
            let lib:Value=c.post(format!("{root}/libraries")).json(&json!({
        "name":name,"sourcePaths":[path(name)],"cacheDir":path("cache"),"containerFilter":[name],
        "folderWatch":false,"variables":{"lang":name},"schedule":vec![false;168],
    })).send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
            ids.push(lib["id"].as_str().unwrap().to_string());
        }
        let src = format!("{root}/libraries/{}", ids[0]);
        let clone: Library = c
            .post(format!("{src}/clone"))
            .json(&json!({"name":"copy","sourcePaths":[path("d")],"cacheDir":path("cache")}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(clone.paused);
        assert_ne!(clone.id, ids[0]);
        assert_eq!(clone.variables["lang"], "a");
        assert_eq!(clone.schedule, vec![false; 168]);
        let mut body = json!({"targetIds":ids[1..],"groups":["filters"]});
        let copy = || c.post(format!("{src}/copy-settings"));
        let preview: Value = copy()
            .json(&body)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(preview["changes"].as_array().unwrap().len(), 2);
        body["previewToken"] = preview["previewToken"].clone();
        db.update_library(
            &ids[2],
            UpdateLibraryRequest {
                priority: Some(7),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            copy().json(&body).send().await.unwrap().status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            db.get_library(&ids[1])
                .await
                .unwrap()
                .unwrap()
                .container_filter,
            vec!["b"]
        );
        body.as_object_mut().unwrap().remove("previewToken");
        let preview: Value = copy()
            .json(&body)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        body["previewToken"] = preview["previewToken"].clone();
        copy()
            .json(&body)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        for (id, name) in ids[1..].iter().zip(["b", "c"]) {
            let lib = db.get_library(id).await.unwrap().unwrap();
            assert_eq!(lib.container_filter, vec!["a"]);
            assert_eq!(lib.source_paths[0], path(name).to_str().unwrap());
            assert_eq!(lib.variables["lang"], name);
        }
        let updates = vec![
            (
                ids[1].clone(),
                UpdateLibraryRequest {
                    name: Some("rollback".into()),
                    ..Default::default()
                },
            ),
            ("absent".into(), UpdateLibraryRequest::default()),
        ];
        assert!(db
            .update_libraries_atomically(updates, None)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(db.get_library(&ids[1]).await.unwrap().unwrap().name, "b");
        c.delete(&src)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let template = starter_flow_templates().into_iter().next().unwrap();
        let flow = db
            .create_flow(CreateFlowRequest {
                name: "Deleted graph".into(),
                description: String::new(),
                graph: template.request.graph,
                is_template: false,
            })
            .await
            .unwrap();
        db.delete_flow(&flow.id).await.unwrap();
        let history: Vec<ConfigRevisionRecord> = c
            .get(format!("{root}/config-history"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(history.len(), 2);
        for entry in history {
            let url = format!(
                "{root}/config-history/{}/{}/{}/recover",
                entry.entity_type.as_str(),
                entry.entity_id,
                entry.revision
            );
            if entry.entity_type == ConfigEntityType::Library {
                assert_eq!(
                    c.post(&url)
                        .json(&json!({"name":" B "}))
                        .send()
                        .await
                        .unwrap()
                        .status(),
                    StatusCode::CONFLICT
                );
            }
            let restored: Value = c
                .post(&url)
                .json(&json!({"name":entry.entity_name}))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_ne!(restored["id"], entry.entity_id);
            match entry.entity_type {
                ConfigEntityType::Library => assert_eq!(restored["paused"], true),
                ConfigEntityType::Flow => assert_eq!(restored["graph"], json!(flow.graph)),
            }
        }
        assert_eq!(std::fs::read(&media).unwrap(), b"untouched");
        server.abort();
    }
}
