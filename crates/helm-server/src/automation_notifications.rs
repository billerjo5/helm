//! Notification-only Flows run on the server. A library/node pair supplies
//! context, never a source path, workload reservation, or synthetic media row.
use crate::AppState;
use anyhow::{anyhow, bail, Result};
use helm_core::{
    AutomationRecord, AutomationRunRecord, FlowRecord, Library, MediaFile, NodeRecord,
};
use helm_flow::{execute_flow_with_context, FlowExecutionOutcome, FlowRuntimeContext};
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch};

pub(super) async fn launch(
    state: &AppState,
    auto: &AutomationRecord,
    source: &str,
    libs: &[String],
    flow: &FlowRecord,
) -> Result<(AutomationRunRecord, String)> {
    for step in &flow.graph.nodes {
        if !matches!(
            step.block_type.as_str(),
            "input_file"
                | "comment"
                | "set_variable"
                | "check_variable"
                | "stop_skip"
                | "fail_flow"
                | "http_webhook"
                | "notify_integration"
        ) {
            bail!("Notification runs cannot use block '{}'", step.block_type);
        }
    }
    let nodes = state.db.list_nodes().await?;
    let each_node = auto.action_config["executionMode"] == "per_node";
    let mut targets = Vec::new();
    for id in libs {
        let lib = state
            .db
            .get_library(id)
            .await?
            .ok_or_else(|| anyhow!("Unknown target library"))?;
        let eligible = nodes
            .iter()
            .filter(|n| {
                n.status == "online"
                    && !n.paused
                    && (n.worker_limits.schedule_disabled
                        || helm_worker::is_within_schedule(&n.schedule))
                    && (auto.target_node_ids.is_empty() || auto.target_node_ids.contains(&n.id))
                    && helm_worker::controls::accepts_library(n, id)
                    && helm_core::node_matches_required_tags(&n.tags, &lib.required_node_tags)
            })
            .collect::<Vec<_>>();
        if eligible.is_empty()
            || !auto
                .target_node_ids
                .iter()
                .all(|n| eligible.iter().any(|node| &node.id == n))
        {
            bail!(
                "No eligible worker context for every selected target in '{}'",
                lib.name
            );
        }
        for node in eligible {
            targets.push((lib.clone(), node));
            if !each_node {
                break;
            }
        }
    }
    if state.db.get_setting("dispatch_paused").await? == Some(Value::Bool(true)) {
        bail!("Dispatch is paused");
    }
    // Keep total_files at zero until completion, as for other synchronous
    // rules. Otherwise the orphan reconciler could finish this run early.
    let node_ids = targets
        .iter()
        .map(|(_, n)| n.id.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let mut run = state
        .db
        .create_automation_run(
            &auto.id,
            source,
            "running",
            "Running notification Flow",
            Some(&flow.id),
            libs,
            &node_ids,
            0,
            false,
        )
        .await?;
    let global_variables = state.db.get_global_variables().await.unwrap_or_default();
    for (seq, (mut lib, node)) in targets.into_iter().enumerate() {
        let id = format!("{}-{seq}", run.id);
        let start = chrono::Utc::now();
        let now = std::time::Instant::now();
        // The engine initializes its cache directory even for variable blocks.
        // Use an existing server-owned directory, never a library source.
        lib.cache_dir = state.data_dir.to_string_lossy().into_owned();
        let runtime = FlowRuntimeContext {
            global_variables: global_variables.clone(),
            node_tags: node.tags.clone(),
            is_embedded: true,
            ..Default::default()
        };
        let outcome = invoke(state, auto, flow, &id, &mut lib, node, &runtime).await;
        if outcome.is_ok() {
            run.completed_files += 1;
        } else {
            run.failed_files += 1;
        }
        let report = json!({
            "id":id,"seq":seq,"library":lib.name,"node":node.name,"file":"Notification",
            "status":if outcome.is_ok(){"completed"}else{"failed"},"jobId":Value::Null,
            "startedAt":start.to_rfc3339(),"elapsedMs":now.elapsed().as_millis(),
            "error":outcome.err().map(|e|e.to_string()),
        });
        if let Err(error) = state
            .db
            .record_notification_report(&run.id, seq as i64, &report)
            .await
        {
            state
                .db
                .finish_automation_run(&run.id, "error", "Unable to save notification report")
                .await?;
            return Err(error);
        }
    }
    run.total_files = run.completed_files + run.failed_files;
    run.status = if run.failed_files > 0 { "error" } else { "ok" }.into();
    run.message = format!(
        "Notification Flow finished with {} successful and {} failed invocations",
        run.completed_files, run.failed_files
    );
    run.finished_at = Some(chrono::Utc::now().to_rfc3339());
    state
        .db
        .finish_notification_run(&run.id, run.completed_files, run.failed_files, &run.message)
        .await?;
    state
        .db
        .record_automation_run(&auto.id, &run.status, &run.message)
        .await?;
    let message = run.message.clone();
    Ok((run, message))
}

async fn invoke(
    state: &AppState,
    auto: &AutomationRecord,
    flow: &FlowRecord,
    id: &str,
    lib: &mut Library,
    node: &NodeRecord,
    runtime: &FlowRuntimeContext,
) -> Result<()> {
    let payload = auto
        .action_config
        .get("payload")
        .cloned()
        .unwrap_or(json!({}));
    lib.variables
        .insert("automation.payload".into(), payload.to_string());
    if let Some(values) = payload.as_object() {
        for (key, value) in values {
            lib.variables.insert(
                format!("automation.payload.{key}"),
                value
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| value.to_string()),
            );
        }
    }
    for (k, v) in [
        ("nodeId", &node.id),
        ("nodeName", &node.name),
        ("libraryId", &lib.id),
        ("libraryName", &lib.name),
    ] {
        lib.variables.insert(format!("automation.{k}"), v.clone());
    }
    let file: MediaFile = serde_json::from_value(json!({
        "id":id,"libraryId":lib.id,"fileName":"Notification","absPath":"","relativePath":"","extension":"",
        "sizeBytes":0,"originalSizeBytes":0,"mtimeMs":0,"status":"queued","healthStatus":"unscanned",
        "audioCodecs":[],"subtitleCodecs":[],"createdAt":"","updatedAt":""
    }))?;
    let (ptx, _) = mpsc::unbounded_channel();
    let (ltx, _) = mpsc::unbounded_channel();
    let (_cancel, cancel_rx) = watch::channel(false);
    let result = execute_flow_with_context(
        id,
        &flow.graph,
        &file,
        lib,
        0,
        &node.capabilities,
        runtime,
        ptx,
        ltx,
        cancel_rx,
    )
    .await?;
    let (hooks, integrations) = match result {
        FlowExecutionOutcome::Skip {
            post_webhooks,
            post_integrations,
            ..
        } => (post_webhooks, post_integrations),
        FlowExecutionOutcome::Fail { message, .. } => bail!("{message}"),
        _ => bail!("Unexpected media action in notification Flow"),
    };
    let event = json!({"automationId":auto.id,"libraryId":lib.id,"nodeId":node.id,"invocationId":id,"payload":payload});
    for hook in hooks {
        helm_flow::send_webhook(&hook.url, &hook.event_name, event.clone())
            .await
            .map_err(|_| anyhow!("Notification webhook delivery failed"))?;
    }
    for note in integrations {
        let target = match state.db.get_integration_with_secret(&note.target).await? {
            Some(found) => found,
            None => state
                .db
                .get_integration_by_name_with_secret(&note.target)
                .await?
                .ok_or_else(|| anyhow!("Unknown notification integration"))?,
        };
        if !target.record.enabled {
            bail!("Notification integration disabled");
        }
        helm_flow::dispatch_integration(&target, &note.event_name, &auto.name, event.clone())
            .await
            .map_err(|_| anyhow!("Notification integration delivery failed"))?;
    }
    Ok(())
}
