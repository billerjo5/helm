use crate::{ApiError, ApiResult, AppState};
use axum::{
    extract::{Path, State},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/nodes/{id}/restart", post(restart))
        .route("/nodes/{id}/disconnect", post(disconnect))
        .route("/nodes/sessions", get(sessions))
        .route("/workers", get(workers))
        .route("/workers/{id}/retire", post(retire))
}

async fn retire(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<helm_core::NodeRecord> {
    state
        .workers
        .retire_worker(&id)
        .await
        .map(Json)
        .map_err(ApiError::conflict)
}
async fn restart(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    stop(state, id, true).await
}
async fn disconnect(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    stop(state, id, false).await
}
async fn stop(state: AppState, id: String, restart: bool) -> ApiResult<Value> {
    let session = state
        .workers
        .request_agent_stop(&id, restart)
        .await
        .map_err(ApiError::conflict)?;
    Ok(Json(
        json!({"nodeId":id,"sessionId":session,"requested":true,"restart":restart}),
    ))
}
async fn sessions(State(state): State<AppState>) -> ApiResult<Value> {
    Ok(Json(state.workers.node_sessions().await))
}
async fn workers(State(state): State<AppState>) -> ApiResult<Vec<Value>> {
    Ok(Json(state.workers.worker_snapshot().await?))
}
