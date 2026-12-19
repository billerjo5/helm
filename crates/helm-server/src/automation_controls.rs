use super::*;
use serde_json::Value;

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Launch {
    library_ids: Option<Vec<String>>,
    target_node_ids: Option<Vec<String>>,
    target_node_names: Option<Vec<String>>,
    payload: Option<serde_json::Map<String, Value>>,
    execute_immediately: Option<bool>,
    bypass_worker_limits: Option<bool>,
    bypass_staged_file_limit: Option<bool>,
}

pub(super) fn validate_policy(cfg: &Value) -> Result<(), String> {
    if let Some(mode) = cfg.get("executionMode") {
        if !matches!(mode.as_str(), Some("files" | "per_library" | "per_node")) {
            return Err("Unknown Flow execution mode".into());
        }
        if mode != "files" && cfg["executeImmediately"] == true {
            return Err("Notification runs do not use transcode capacity overrides".into());
        }
    }
    for key in [
        "executeImmediately",
        "bypassWorkerLimits",
        "bypassStagedFileLimit",
    ] {
        if cfg.get(key).is_some_and(|v| !v.is_boolean()) {
            return Err(format!("{key} must be a boolean"));
        }
    }
    if cfg["executeImmediately"] != true
        && (cfg["bypassWorkerLimits"] == true || cfg["bypassStagedFileLimit"] == true)
    {
        return Err("Capacity overrides require immediate execution".into());
    }
    if let Some(payload) = cfg.get("payload") {
        if !payload.is_object() || payload.to_string().len() > 32768 {
            return Err("Payload must be a JSON object up to 32 KiB".into());
        }
    }
    if let Some(scope) = cfg.get("fileScope") {
        if !matches!(
            scope.as_str(),
            Some("all" | "queued" | "all_eligible" | "errors" | "error" | "unprocessed")
        ) {
            return Err("Unknown file scope".into());
        }
    }
    Ok(())
}

fn merge_payload(base: &mut Value, patch: Value) {
    match (base, patch) {
        (Value::Object(current), Value::Object(changes)) => {
            for (k, v) in changes {
                merge_payload(current.entry(k).or_insert(Value::Null), v);
            }
        }
        (base, replacement) => *base = replacement,
    }
}

impl Launch {
    pub(super) async fn apply(
        mut self,
        state: &AppState,
        auto: &mut AutomationRecord,
        target: RunTargets,
    ) -> Result<(), ApiError> {
        if target.library_id.is_some() && self.library_ids.is_some()
            || target.node_id.is_some() && self.target_node_ids.is_some()
        {
            return Err(ApiError::bad_request(
                "Specify targets once in the query or JSON body",
            ));
        }
        if let Some(id) = target.library_id {
            self.library_ids = Some(vec![id]);
        }
        if let Some(id) = target.node_id {
            self.target_node_ids = Some(vec![id]);
        }
        if auto.action_type != "run_flow" {
            if self.library_ids.is_some()
                || self.target_node_ids.is_some()
                || self.target_node_names.is_some()
                || self.payload.is_some()
                || self.execute_immediately.is_some()
                || self.bypass_worker_limits.is_some()
                || self.bypass_staged_file_limit.is_some()
            {
                return Err(ApiError::bad_request(
                    "Only Flow runs support launch overrides",
                ));
            }
            return Ok(());
        }
        if let Some(ids) = self.library_ids {
            let allowed = automations::effective_target_libraries(
                auto.target_library_id.as_deref(),
                &auto.target_library_ids,
            );
            if ids.is_empty() || ids.iter().any(|id| !allowed.contains(id)) {
                return Err(ApiError::bad_request("Select configured target libraries"));
            }
            let existing = state.db.list_libraries().await?;
            if ids
                .iter()
                .any(|id| !existing.iter().any(|lib| lib.id == *id))
            {
                return Err(ApiError::bad_request("A target library no longer exists"));
            }
            auto.target_library_ids = automations::effective_target_libraries(None, &ids);
            auto.target_library_id = None;
        }
        if self.target_node_ids.is_some() || self.target_node_names.is_some() {
            if self.target_node_ids.is_some() && self.target_node_names.is_some() {
                return Err(ApiError::bad_request("Select nodes by name or by ID"));
            }
            let nodes = state.db.list_nodes().await?;
            let mut ids = self.target_node_ids.unwrap_or_default();
            for name in self.target_node_names.unwrap_or_default() {
                let matches: Vec<_> = nodes.iter().filter(|n| n.name == name).collect();
                if matches.len() != 1 {
                    return Err(ApiError::bad_request("Node name is unknown or ambiguous"));
                }
                ids.push(matches[0].id.clone());
            }
            if ids.is_empty()
                || ids.iter().any(|id| {
                    !nodes.iter().any(|n| n.id == *id)
                        || (!auto.target_node_ids.is_empty() && !auto.target_node_ids.contains(id))
                })
            {
                return Err(ApiError::bad_request("Select eligible target nodes"));
            }
            ids.sort();
            ids.dedup();
            auto.target_node_ids = ids;
        }
        let cfg = &mut auto.action_config;
        if cfg.is_null() {
            *cfg = json!({});
        }
        if !cfg.is_object() {
            return Err(ApiError::bad_request(
                "Expected an action configuration object",
            ));
        }
        if let Some(payload) = self.payload {
            merge_payload(&mut cfg["payload"], Value::Object(payload));
        }
        if self.execute_immediately == Some(false) {
            cfg["bypassWorkerLimits"] = json!(false);
            cfg["bypassStagedFileLimit"] = json!(false);
        }
        for (key, value) in [
            ("executeImmediately", self.execute_immediately),
            ("bypassWorkerLimits", self.bypass_worker_limits),
            ("bypassStagedFileLimit", self.bypass_staged_file_limit),
        ] {
            if let Some(flag) = value {
                cfg[key] = json!(flag);
            }
        }
        validate_policy(cfg).map_err(ApiError::bad_request)
    }
}

pub(super) async fn get(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<AutomationRecord> {
    Ok(Json(state.db.get_automation(&id).await?.ok_or_else(
        || ApiError::not_found("Automation not found"),
    )?))
}

#[derive(Deserialize)]
pub(super) struct Page {
    after: Option<i64>,
}

pub(super) async fn details(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(page): Query<Page>,
) -> ApiResult<Vec<Value>> {
    Ok(Json(
        state
            .db
            .automation_run_details(&id, page.after.unwrap_or(-1))
            .await?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
#[derive(Default)]
pub(super) struct Clear {
    run_ids: Vec<String>,
    all_finished: bool,
}

pub(super) async fn clear(
    State(state): State<AppState>,
    Json(req): Json<Clear>,
) -> ApiResult<Value> {
    if req.all_finished != req.run_ids.is_empty() {
        return Err(ApiError::bad_request(
            "Provide runIds or allFinished, never both",
        ));
    }
    let deleted = state
        .db
        .clear_automation_history(&req.run_ids, req.all_finished)
        .await?;
    Ok(Json(json!({"deleted":deleted})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_policy_requires_explicit_flags_and_merges_nested_payloads() {
        let mut payload = json!({"video":{"crf":15,"preset":"medium"},"user":"default"});
        merge_payload(&mut payload, json!({"video":{"crf":21}}));
        assert_eq!(
            payload,
            json!({"video":{"crf":21,"preset":"medium"},"user":"default"})
        );
        assert!(validate_policy(&json!({"bypassWorkerLimits":true})).is_err());
        assert!(validate_policy(&json!({"executeImmediately":"false"})).is_err());
        assert!(
            validate_policy(&json!({"executeImmediately":true,"bypassStagedFileLimit":true}))
                .is_ok()
        );
    }
}
