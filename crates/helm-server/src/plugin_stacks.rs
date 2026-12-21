use super::*;
use serde::Serialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Step {
    id: String,
    enabled: bool,
    inputs: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SaveStack {
    revision: String,
    steps: Vec<Step>,
    #[serde(default)]
    replace_flow: bool,
}

fn snapshot(library: &Library, flow: Option<&FlowRecord>) -> Value {
    let steps = flow
        .filter(|f| f.version == 1)
        .and_then(|f| f.graph.nodes.iter().find(|n| n.block_type == "input_file"))
        .and_then(|n| n.config.get("pluginStack"))
        .and_then(|raw| serde_json::from_value::<Vec<Step>>(raw.clone()).ok());
    let revision = hex::encode(Sha256::digest(
        json!([
            library.updated_at,
            library.flow_id,
            flow.map(|f| &f.updated_at)
        ])
        .to_string(),
    ));
    json!({"revision":revision,"flowId":library.flow_id,"requiresReplacement":library.flow_id.is_some() && steps.is_none(),"steps":steps.unwrap_or_default()})
}

async fn current(state: &AppState, id: &str) -> Result<(Library, Value), ApiError> {
    let library = state
        .db
        .get_library(id)
        .await?
        .ok_or_else(|| ApiError::not_found("Library not found"))?;
    let flow = match &library.flow_id {
        Some(fid) => state.db.get_flow(fid).await?,
        None => None,
    };
    let data = snapshot(&library, flow.as_ref());
    Ok((library, data))
}

pub async fn read(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Value> {
    Ok(Json(current(&state, &id).await?.1))
}

fn compile(steps: &[Step], installed: &[PluginRecord]) -> Result<FlowGraph, String> {
    if steps.len() > 128 {
        return Err("A stack can contain up to 128 steps".into());
    }
    let mut graph = FlowGraph::default();
    let mut add = |id: &str, kind: &str, label: &str, x: f64, y: f64, config: Value| {
        graph.nodes.push(FlowNode {
            id: id.into(),
            block_type: kind.into(),
            label: label.into(),
            position: FlowPosition { x, y },
            config: config.as_object().cloned().unwrap_or_default(),
        });
    };
    let mut link = |src: &str, port: &str, dst: &str| {
        graph.edges.push(FlowEdge {
            id: format!("{src}-{port}"),
            source: src.into(),
            source_handle: port.into(),
            target: dst.into(),
            target_handle: "in".into(),
        });
    };
    add(
        "input",
        "input_file",
        "Input",
        0.,
        0.,
        json!({"pluginStack":steps}),
    );
    let mut last = "input".to_string();
    let mut port = "out";
    let mut y = 210.;
    for (i, step) in steps.iter().enumerate() {
        if !step.enabled {
            continue;
        }
        let plugin = installed
            .iter()
            .find(|p| p.slug == step.id && p.enabled)
            .ok_or_else(|| {
                format!(
                    "Step {} needs an installed, enabled plugin named {}",
                    i + 1,
                    step.id
                )
            })?;
        let id = format!("step-{}", i + 1);
        add(
            &id,
            "external_plugin",
            &plugin.name,
            0.,
            y,
            json!({"pluginSlug":step.id,"timeoutSecs":plugin.timeout_secs,"configJson":Value::Object(step.inputs.clone()).to_string()}),
        );
        link(&last, port, &id);
        for (handle, block, label, config, x) in [
            (
                "alt",
                "stop_skip",
                "Skip",
                json!({"reason":format!("{} returned false",plugin.name)}),
                360.,
            ),
            (
                "fail",
                "fail_flow",
                "Failed",
                json!({"message":format!("{} failed",plugin.name)}),
                720.,
            ),
        ] {
            let terminal = format!("{id}-{handle}");
            add(&terminal, block, label, x, y, config);
            link(&id, handle, &terminal);
        }
        last = id;
        port = "pass";
        y += 210.;
    }
    if last == "input" {
        add(
            "end",
            "stop_skip",
            "No active steps",
            0.,
            y,
            json!({"reason":"Stack has no enabled plugins"}),
        );
    } else {
        add(
            "end",
            "stage_for_approval",
            "Hold for approval",
            0.,
            y,
            json!({}),
        );
    }
    link(&last, port, "end");
    validate_flow_graph(&graph)?;
    Ok(graph)
}

pub async fn save(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<SaveStack>,
) -> ApiResult<Value> {
    let _scan = state.watchers.library_lock(&id).await.lock_owned().await;
    let _guard = state.workers.lock_state().await;
    let (library, old) = current(&state, &id).await?;
    if old["revision"] != body.revision {
        return Err(ApiError::conflict(
            "Library or Flow changed. Reload the stack before saving.",
        ));
    }
    if old["requiresReplacement"] == true && !body.replace_flow {
        return Err(ApiError::conflict(
            "This library uses a separate Flow. Explicitly replace its assignment first.",
        ));
    }
    let graph =
        compile(&body.steps, &state.db.list_plugins().await?).map_err(ApiError::bad_request)?;
    state
        .db
        .assign_stack_flow(library, graph)
        .await?
        .ok_or_else(|| ApiError::conflict("Library changed during save"))?;
    state.workers.notify_work();
    Ok(Json(current(&state, &id).await?.1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_steps_are_inert_but_preserve_their_inputs() {
        let mut steps = vec![Step {
            id: "missing-filter".into(),
            enabled: false,
            inputs: Map::from_iter([("keep".into(), json!(false))]),
        }];
        let graph = compile(&steps, &[]).unwrap();
        assert_eq!(graph.nodes.len(), 2);
        assert_eq!(
            graph.nodes[0].config["pluginStack"][0]["inputs"]["keep"],
            false
        );
        assert_eq!(graph.nodes[1].block_type, "stop_skip");
        steps[0].enabled = true;
        assert!(compile(&steps, &[]).unwrap_err().contains("missing-filter"));
        assert!(compile(&vec![steps[0].clone(); 129], &[]).is_err());
    }
}
