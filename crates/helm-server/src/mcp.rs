use std::collections::BTreeMap;

use anyhow::{anyhow, Result};
use axum::extract::{Extension, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use helm_core::{ApiKeyScope, QueueOrder};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::auth::AuthIdentity;
use crate::{filter_public_settings, ApiError, ApiResult, AppState};

pub const MCP_SETTINGS_KEY: &str = "mcp_settings";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpToolCategory {
    Read,
    Write,
    Destructive,
    RawApi,
}

impl McpToolCategory {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Destructive => "destructive",
            Self::RawApi => "raw_api",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpPermissionSet {
    pub allow_read: bool,
    pub allow_write: bool,
    pub allow_destructive: bool,
    pub allow_variables: bool,
    pub allow_raw_api: bool,
}

impl Default for McpPermissionSet {
    fn default() -> Self {
        Self {
            allow_read: true,
            allow_write: false,
            allow_destructive: false,
            allow_variables: false,
            allow_raw_api: false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpEnvLocks {
    pub enabled: Option<bool>,
    pub permissions: Option<McpPermissionSet>,
}

pub fn parse_env_bool(var_name: &str, raw: &str) -> Result<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" | "enabled" => Ok(true),
        "false" | "0" | "no" | "off" | "disabled" => Ok(false),
        other => Err(anyhow!(
            "Invalid {var_name} '{other}' (expected true/false, 1/0, on/off, enabled/disabled)"
        )),
    }
}

pub fn parse_env_permissions(raw: &str) -> Result<McpPermissionSet> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(anyhow!(
            "HELM_MCP_PERMISSIONS cannot be empty (use 'none', 'read', 'write', 'destructive', 'variables', 'raw', or 'all')"
        ));
    }
    let mut perms = McpPermissionSet {
        allow_read: false,
        allow_write: false,
        allow_destructive: false,
        allow_variables: false,
        allow_raw_api: false,
    };
    for part in trimmed.split([',', ' ', ';']).filter(|s| !s.is_empty()) {
        match part.trim().to_ascii_lowercase().as_str() {
            "none" | "off" => {}
            "all" | "*" => {
                perms.allow_read = true;
                perms.allow_write = true;
                perms.allow_destructive = true;
                perms.allow_variables = true;
                perms.allow_raw_api = true;
            }
            "read" => perms.allow_read = true,
            "write" => perms.allow_write = true,
            "destructive" | "delete" => perms.allow_destructive = true,
            "variables" | "variable" | "vars" | "secrets" | "secret" => {
                perms.allow_variables = true;
            }
            "raw" | "raw_api" | "rawapi" | "db" | "api" => perms.allow_raw_api = true,
            other => {
                return Err(anyhow!(
                    "Invalid HELM_MCP_PERMISSIONS token '{other}' (expected none, read, write, destructive, variables, raw, or all)"
                ));
            }
        }
    }
    Ok(perms)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredMcpSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub allow_read: bool,
    #[serde(default)]
    pub allow_write: bool,
    #[serde(default)]
    pub allow_destructive: bool,
    #[serde(default)]
    pub allow_variables: bool,
    #[serde(default)]
    pub allow_raw_api: bool,
}

fn default_true() -> bool {
    true
}

impl Default for StoredMcpSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            allow_read: true,
            allow_write: false,
            allow_destructive: false,
            allow_variables: false,
            allow_raw_api: false,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateMcpSettingsRequest {
    pub enabled: Option<bool>,
    pub allow_read: Option<bool>,
    pub allow_write: Option<bool>,
    pub allow_destructive: Option<bool>,
    pub allow_variables: Option<bool>,
    pub allow_raw_api: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpLocksView {
    pub enabled: bool,
    pub permissions: bool,
    pub enabled_env_var: &'static str,
    pub permissions_env_var: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolSummary {
    pub name: &'static str,
    pub category: &'static str,
    pub description: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpSettingsView {
    pub enabled: bool,
    pub allow_read: bool,
    pub allow_write: bool,
    pub allow_destructive: bool,
    pub allow_variables: bool,
    pub allow_raw_api: bool,
    pub locks: McpLocksView,
    pub has_seeded_mcp_token: bool,
    pub endpoint: String,
    pub tool_count: usize,
    pub effective_tools: Vec<McpToolSummary>,
}

#[derive(Debug, Clone, Copy)]
struct McpToolDef {
    name: &'static str,
    category: McpToolCategory,
    description: &'static str,
    input_schema: fn() -> Value,
}

fn empty_schema() -> Value {
    json!({ "type": "object", "properties": {}, "additionalProperties": false })
}

fn list_files_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "libraryId": { "type": "string", "description": "Optional library ID filter" },
            "status": { "type": "string", "description": "Optional status filter (queued, processing, staged, completed, skipped, error)" },
            "search": { "type": "string", "description": "Optional filename substring filter" },
            "limit": { "type": "integer", "minimum": 1, "maximum": 200, "default": 50 }
        }
    })
}

fn list_jobs_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "status": { "type": "string", "description": "Optional job status filter (queued, running, completed, failed, cancelled)" },
            "limit": { "type": "integer", "minimum": 1, "maximum": 200, "default": 50 }
        }
    })
}

fn scan_library_schema() -> Value {
    json!({
        "type": "object",
        "required": ["libraryId"],
        "properties": {
            "libraryId": { "type": "string", "description": "Target library ID" },
            "fresh": { "type": "boolean", "default": false, "description": "Force fresh re-probe of existing files" }
        }
    })
}

fn file_id_schema() -> Value {
    json!({
        "type": "object",
        "required": ["fileId"],
        "properties": {
            "fileId": { "type": "string", "description": "Scanned media file ID" }
        }
    })
}

fn file_priority_schema() -> Value {
    json!({
        "type": "object",
        "required": ["fileId", "priority"],
        "properties": {
            "fileId": { "type": "string", "description": "Scanned media file ID" },
            "priority": { "type": "integer", "minimum": -1000, "maximum": 1000 }
        }
    })
}

fn update_setting_schema() -> Value {
    json!({
        "type": "object",
        "required": ["key", "value"],
        "properties": {
            "key": { "type": "string", "description": "Public setting key (e.g. queue_order)" },
            "value": { "description": "JSON setting value" }
        }
    })
}

fn create_sample_schema() -> Value {
    json!({
        "type": "object",
        "required": ["fileId"],
        "properties": {
            "fileId": { "type": "string", "description": "Scanned media file ID" },
            "durationSecs": { "type": "number", "minimum": 0.5, "maximum": 300, "default": 30 },
            "startSecs": { "type": "number", "minimum": 0, "maximum": 86400, "default": 0 }
        }
    })
}

fn cancel_job_schema() -> Value {
    json!({
        "type": "object",
        "required": ["jobId"],
        "properties": {
            "jobId": { "type": "string", "description": "Active or queued job ID" }
        }
    })
}

fn library_id_schema() -> Value {
    json!({
        "type": "object",
        "required": ["libraryId"],
        "properties": {
            "libraryId": { "type": "string", "description": "Library ID" }
        }
    })
}

fn db_export_schema() -> Value {
    json!({
        "type": "object",
        "required": ["collection"],
        "properties": {
            "collection": { "type": "string", "description": "Collection: libraries, files, jobs, nodes, flows, automations, plugins, integrations, settings" },
            "id": { "type": "string", "description": "Optional record ID" },
            "limit": { "type": "integer", "minimum": 1, "maximum": 500, "default": 100 },
            "offset": { "type": "integer", "minimum": 0, "default": 0 }
        }
    })
}

fn system_debug_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "category": { "type": "string", "description": "Optional category: server, database, workers, queues, auth, env, processes, integrations" }
        }
    })
}

const TOOL_CATALOG: &[McpToolDef] = &[
    // Read-only tools
    McpToolDef {
        name: "helm_dashboard_summary",
        category: McpToolCategory::Read,
        description: "Return Helm server version, uptime, queue counts, active jobs, and space saved.",
        input_schema: empty_schema,
    },
    McpToolDef {
        name: "helm_list_libraries",
        category: McpToolCategory::Read,
        description: "List all configured media libraries and their folder/flow settings.",
        input_schema: empty_schema,
    },
    McpToolDef {
        name: "helm_list_files",
        category: McpToolCategory::Read,
        description: "List scanned media files filtered by library, status, or filename search.",
        input_schema: list_files_schema,
    },
    McpToolDef {
        name: "helm_list_jobs",
        category: McpToolCategory::Read,
        description: "List recent or active transcode and health-check jobs.",
        input_schema: list_jobs_schema,
    },
    McpToolDef {
        name: "helm_list_nodes",
        category: McpToolCategory::Read,
        description: "List embedded and remote worker nodes with online status and limits.",
        input_schema: empty_schema,
    },
    McpToolDef {
        name: "helm_list_flows",
        category: McpToolCategory::Read,
        description: "List configured media processing flows.",
        input_schema: empty_schema,
    },
    McpToolDef {
        name: "helm_get_settings",
        category: McpToolCategory::Read,
        description: "Read public server settings (auth/SSO/MCP secrets are never exposed).",
        input_schema: empty_schema,
    },
    McpToolDef {
        name: "helm_get_variables",
        category: McpToolCategory::Read,
        description: "Read global Flow variables (values are redacted unless MCP variable access is enabled).",
        input_schema: empty_schema,
    },
    McpToolDef {
        name: "helm_servers_summary",
        category: McpToolCategory::Read,
        description: "Aggregate live status, nodes, active jobs, and queues across local and remote Helm servers.",
        input_schema: empty_schema,
    },
    // Non-destructive write tools
    McpToolDef {
        name: "helm_scan_library",
        category: McpToolCategory::Write,
        description: "Trigger a library folder scan for new or updated media files.",
        input_schema: scan_library_schema,
    },
    McpToolDef {
        name: "helm_requeue_file",
        category: McpToolCategory::Write,
        description: "Requeue an idle media file for transcoding.",
        input_schema: file_id_schema,
    },
    McpToolDef {
        name: "helm_set_file_priority",
        category: McpToolCategory::Write,
        description: "Update per-file queue priority (-1000..=1000).",
        input_schema: file_priority_schema,
    },
    McpToolDef {
        name: "helm_update_setting",
        category: McpToolCategory::Write,
        description: "Update a non-sensitive global server setting (e.g. queue_order).",
        input_schema: update_setting_schema,
    },
    McpToolDef {
        name: "helm_create_sample",
        category: McpToolCategory::Write,
        description: "Generate a short FFmpeg sample clip from a scanned media file while keeping the source intact.",
        input_schema: create_sample_schema,
    },
    // Destructive tools
    McpToolDef {
        name: "helm_cancel_job",
        category: McpToolCategory::Destructive,
        description: "Cancel a queued or currently running job.",
        input_schema: cancel_job_schema,
    },
    McpToolDef {
        name: "helm_delete_file",
        category: McpToolCategory::Destructive,
        description: "Delete an idle media file record from the Helm database (does not delete media from disk).",
        input_schema: file_id_schema,
    },
    McpToolDef {
        name: "helm_delete_library",
        category: McpToolCategory::Destructive,
        description: "Delete a media library configuration from Helm.",
        input_schema: library_id_schema,
    },
    // Raw API / DB tools
    McpToolDef {
        name: "helm_db_export",
        category: McpToolCategory::RawApi,
        description: "Run a read-only database collection export (secrets and credential hashes are excluded).",
        input_schema: db_export_schema,
    },
    McpToolDef {
        name: "helm_system_debug",
        category: McpToolCategory::RawApi,
        description: "Inspect consolidated server diagnostics or a specific diagnostics category.",
        input_schema: system_debug_schema,
    },
];

pub async fn load_effective_settings(state: &AppState) -> Result<StoredMcpSettings, ApiError> {
    let mut cfg = match state.db.get_setting(MCP_SETTINGS_KEY).await? {
        Some(val) => serde_json::from_value::<StoredMcpSettings>(val).unwrap_or_default(),
        None => StoredMcpSettings::default(),
    };
    let locks = &state.auth_runtime.mcp_env_locks;
    if let Some(enabled) = locks.enabled {
        cfg.enabled = enabled;
    }
    if let Some(perms) = locks.permissions {
        cfg.allow_read = perms.allow_read;
        cfg.allow_write = perms.allow_write;
        cfg.allow_destructive = perms.allow_destructive;
        cfg.allow_variables = perms.allow_variables;
        cfg.allow_raw_api = perms.allow_raw_api;
    }
    Ok(cfg)
}

fn caller_effective_permissions(
    cfg: &StoredMcpSettings,
    identity: Option<&AuthIdentity>,
) -> McpPermissionSet {
    let base = McpPermissionSet {
        allow_read: cfg.allow_read,
        allow_write: cfg.allow_write,
        allow_destructive: cfg.allow_destructive,
        allow_variables: cfg.allow_variables,
        allow_raw_api: cfg.allow_raw_api,
    };
    let Some(id) = identity else {
        // Open mode (auth disabled)
        return base;
    };
    if id.auth_method == "mcp_token" || id.scope == ApiKeyScope::Admin {
        return base;
    }
    match id.scope {
        ApiKeyScope::Admin => base,
        ApiKeyScope::Write => McpPermissionSet {
            allow_read: base.allow_read,
            allow_write: base.allow_write,
            allow_destructive: base.allow_destructive,
            allow_variables: base.allow_variables,
            // Raw API / DB diagnostics remain admin-only even if enabled globally
            allow_raw_api: false,
        },
        ApiKeyScope::Read => McpPermissionSet {
            allow_read: base.allow_read,
            allow_write: false,
            allow_destructive: false,
            allow_variables: base.allow_variables,
            allow_raw_api: false,
        },
    }
}

fn tool_permitted(
    tool: &McpToolDef,
    perms: McpPermissionSet,
    identity: Option<&AuthIdentity>,
) -> bool {
    // A global setting is an administrative operation even when writes are enabled.
    if tool.name == "helm_update_setting"
        && identity.is_some_and(|i| i.auth_method != "mcp_token" && i.scope != ApiKeyScope::Admin)
    {
        return false;
    }
    let cat = tool.category;
    match cat {
        McpToolCategory::Read => perms.allow_read,
        McpToolCategory::Write => perms.allow_write,
        McpToolCategory::Destructive => perms.allow_destructive,
        McpToolCategory::RawApi => perms.allow_raw_api,
    }
}

fn build_settings_view(
    state: &AppState,
    cfg: &StoredMcpSettings,
    identity: Option<&AuthIdentity>,
) -> McpSettingsView {
    let eff = caller_effective_permissions(cfg, identity);
    let effective_tools: Vec<McpToolSummary> = if cfg.enabled {
        TOOL_CATALOG
            .iter()
            .filter(|t| tool_permitted(t, eff, identity))
            .map(|t| McpToolSummary {
                name: t.name,
                category: t.category.as_str(),
                description: t.description,
            })
            .collect()
    } else {
        Vec::new()
    };
    let locks = &state.auth_runtime.mcp_env_locks;
    McpSettingsView {
        enabled: cfg.enabled,
        allow_read: cfg.allow_read,
        allow_write: cfg.allow_write,
        allow_destructive: cfg.allow_destructive,
        allow_variables: cfg.allow_variables,
        allow_raw_api: cfg.allow_raw_api,
        locks: McpLocksView {
            enabled: locks.enabled.is_some(),
            permissions: locks.permissions.is_some(),
            enabled_env_var: "HELM_MCP_ENABLED",
            permissions_env_var: "HELM_MCP_PERMISSIONS",
        },
        has_seeded_mcp_token: state.auth_runtime.mcp_token_hash.is_some(),
        endpoint: format!("{}/api/v1/mcp", state.runtime.base_path),
        tool_count: effective_tools.len(),
        effective_tools,
    }
}

/// `GET /api/v1/mcp/settings` and `GET /api/v2/mcp-settings`
pub async fn get_mcp_settings(
    State(state): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
) -> ApiResult<McpSettingsView> {
    let cfg = load_effective_settings(&state).await?;
    Ok(Json(build_settings_view(
        &state,
        &cfg,
        identity.as_ref().map(|e| &e.0),
    )))
}

/// `PUT /api/v1/mcp/settings` and `POST /api/v2/admin/mcp-settings` (admin-only)
pub async fn update_mcp_settings(
    State(state): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(req): Json<UpdateMcpSettingsRequest>,
) -> ApiResult<McpSettingsView> {
    let locks = &state.auth_runtime.mcp_env_locks;
    if let (Some(locked_enabled), Some(req_enabled)) = (locks.enabled, req.enabled) {
        if req_enabled != locked_enabled {
            return Err(ApiError::conflict(
                "MCP availability is locked by environment variable HELM_MCP_ENABLED and cannot be overridden via the API or UI",
            ));
        }
    }
    if let Some(locked_perms) = locks.permissions {
        let mismatch = req.allow_read.is_some_and(|v| v != locked_perms.allow_read)
            || req
                .allow_write
                .is_some_and(|v| v != locked_perms.allow_write)
            || req
                .allow_destructive
                .is_some_and(|v| v != locked_perms.allow_destructive)
            || req
                .allow_variables
                .is_some_and(|v| v != locked_perms.allow_variables)
            || req
                .allow_raw_api
                .is_some_and(|v| v != locked_perms.allow_raw_api);
        if mismatch {
            return Err(ApiError::conflict(
                "MCP permissions are locked by environment variable HELM_MCP_PERMISSIONS and cannot be overridden via the API or UI",
            ));
        }
    }

    // Save only unlocked preferences. Removing a startup override must restore
    // the original policy, even if an unrelated field was edited meanwhile.
    static SAVE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = SAVE.lock().await;
    let mut next: StoredMcpSettings = state
        .db
        .get_setting(MCP_SETTINGS_KEY)
        .await?
        .map(serde_json::from_value)
        .transpose()
        .map_err(|_| ApiError::internal("Invalid stored MCP configuration"))?
        .unwrap_or_default();
    if let Some(v) = req.enabled.filter(|_| locks.enabled.is_none()) {
        next.enabled = v;
    }
    if let Some(v) = req.allow_read.filter(|_| locks.permissions.is_none()) {
        next.allow_read = v;
    }
    if let Some(v) = req.allow_write.filter(|_| locks.permissions.is_none()) {
        next.allow_write = v;
    }
    if let Some(v) = req
        .allow_destructive
        .filter(|_| locks.permissions.is_none())
    {
        next.allow_destructive = v;
    }
    if let Some(v) = req.allow_variables.filter(|_| locks.permissions.is_none()) {
        next.allow_variables = v;
    }
    if let Some(v) = req.allow_raw_api.filter(|_| locks.permissions.is_none()) {
        next.allow_raw_api = v;
    }

    let serialized = serde_json::to_value(&next)
        .map_err(|e| ApiError::internal(format!("Failed to serialize MCP settings: {e}")))?;
    state.db.set_setting(MCP_SETTINGS_KEY, &serialized).await?;

    let effective = load_effective_settings(&state).await?;
    Ok(Json(build_settings_view(
        &state,
        &effective,
        identity.as_ref().map(|e| &e.0),
    )))
}

#[derive(Debug, Deserialize)]
pub struct JsonRpcRequest {
    #[allow(dead_code)]
    pub jsonrpc: Option<String>,
    #[serde(default)]
    pub id: Value,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

fn rpc_ok(id: Value, result: Value) -> Response {
    (
        StatusCode::OK,
        Json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        })),
    )
        .into_response()
}

fn rpc_err(status: StatusCode, id: Value, code: i32, message: impl Into<String>) -> Response {
    (
        status,
        Json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": code,
                "message": message.into(),
            }
        })),
    )
        .into_response()
}

fn hide_variable_values(data: &mut Value) {
    match data {
        Value::Array(items) => items.iter_mut().for_each(hide_variable_values),
        Value::Object(obj) => {
            if obj.get("key").and_then(Value::as_str) == Some("global_variables") {
                obj.remove("value");
            }
            for (k, v) in obj.iter_mut() {
                if matches!(
                    k.as_str(),
                    "variables"
                        | "global_variables"
                        | "globalVariables"
                        | "commandPreview"
                        | "errorSummary"
                        | "graph"
                        | "scriptContent"
                        | "actionConfig"
                ) {
                    *v = Value::String("[REDACTED]".into());
                } else {
                    hide_variable_values(v);
                }
            }
        }
        _ => {}
    }
}

fn tool_text_result(data: Value) -> Value {
    let text = serde_json::to_string_pretty(&data).unwrap_or_else(|_| data.to_string());
    json!({
        "content": [{ "type": "text", "text": text }],
        "structuredContent": data,
        "isError": false,
    })
}

async fn execute_tool(
    state: &AppState,
    name: &str,
    args: &Value,
    perms: McpPermissionSet,
) -> Result<Value, ApiError> {
    match name {
        "helm_dashboard_summary" => {
            let uptime = state.started_at.elapsed().as_secs();
            let dash = state.db.dashboard_summary(&state.version, uptime).await?;
            Ok(serde_json::to_value(dash).unwrap_or(Value::Null))
        }
        "helm_list_libraries" => {
            let libs = state.db.list_libraries().await?;
            Ok(json!({ "count": libs.len(), "libraries": libs }))
        }
        "helm_list_files" => {
            let limit = args["limit"].as_i64().unwrap_or(50).clamp(1, 200);
            let page = state
                .db
                .list_files(helm_db::FileQuery {
                    library_id: args["libraryId"].as_str().map(str::to_string),
                    status: args["status"].as_str().map(str::to_string),
                    search: args["search"].as_str().map(str::to_string),
                    limit,
                    offset: 0,
                    ..Default::default()
                })
                .await?;
            Ok(serde_json::to_value(page).unwrap_or(Value::Null))
        }
        "helm_list_jobs" => {
            let limit = args["limit"].as_i64().unwrap_or(50).clamp(1, 200);
            let status = args["status"].as_str();
            let jobs = state.db.list_jobs(limit, status, None).await?;
            Ok(json!({ "count": jobs.len(), "jobs": jobs }))
        }
        "helm_list_nodes" => {
            let nodes = state.db.list_nodes().await?;
            Ok(json!({ "count": nodes.len(), "nodes": nodes }))
        }
        "helm_list_flows" => {
            // Graphs can contain literal credentials, variable assignments and script bodies.
            let flows: Vec<_> = state.db.list_flows().await?.into_iter().map(|f|
                json!({"id":f.id,"name":f.name,"version":f.version,"isTemplate":f.is_template})
            ).collect();
            Ok(json!({ "count": flows.len(), "flows": flows }))
        }
        "helm_get_settings" => {
            let map = filter_public_settings(state.db.list_settings().await?);
            Ok(Value::Object(map))
        }
        "helm_get_variables" => {
            let raw_vars = state.db.get_global_variables().await?;
            if perms.allow_variables {
                Ok(json!({
                    "redacted": false,
                    "count": raw_vars.len(),
                    "variables": raw_vars,
                }))
            } else {
                let redacted: BTreeMap<String, String> = raw_vars
                    .keys()
                    .map(|k| (k.clone(), "[REDACTED]".to_string()))
                    .collect();
                Ok(json!({
                    "redacted": true,
                    "count": redacted.len(),
                    "variables": redacted,
                    "note": "Variable values are redacted by MCP policy (enable allowVariables to expose values)",
                }))
            }
        }
        "helm_servers_summary" => {
            let summary = crate::servers::compute_servers_summary(state).await?;
            Ok(serde_json::to_value(summary).unwrap_or(Value::Null))
        }
        "helm_scan_library" => {
            let lib_id = args["libraryId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ApiError::bad_request("libraryId is required"))?;
            let fresh = args["fresh"].as_bool().unwrap_or(false);
            if fresh && !perms.allow_destructive {
                return Err(ApiError::forbidden(
                    "A fresh scan requires destructive permission",
                ));
            }
            let res = state
                .watchers
                .scan_library(lib_id, fresh)
                .await
                .map_err(|e| ApiError::bad_request(format!("Scan failed: {e}")))?;
            if res.added > 0 || res.updated > 0 {
                state.workers.notify_work();
            }
            Ok(serde_json::to_value(res).unwrap_or(Value::Null))
        }
        "helm_requeue_file" => {
            let id = args["fileId"]
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or_else(|| ApiError::bad_request("Missing target ID"))?;
            let Json(result) =
                crate::requeue_file(State(state.clone()), axum::extract::Path(id.to_owned()))
                    .await?;
            Ok(json!(result))
        }
        "helm_set_file_priority" => {
            let file_id = args["fileId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ApiError::bad_request("fileId is required"))?;
            let priority = args["priority"]
                .as_i64()
                .ok_or_else(|| ApiError::bad_request("priority integer is required"))?;
            if !(-1000..=1000).contains(&priority) {
                return Err(ApiError::bad_request(
                    "priority must be between -1000 and 1000",
                ));
            }
            let updated = state
                .db
                .update_file_queue_priority(file_id, priority as i32)
                .await?
                .ok_or_else(|| ApiError::not_found("File not found"))?;
            state.workers.notify_work();
            Ok(serde_json::to_value(updated).unwrap_or(Value::Null))
        }
        "helm_update_setting" => {
            let key = args["key"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ApiError::bad_request("key is required"))?;
            let value = args
                .get("value")
                .cloned()
                .ok_or_else(|| ApiError::bad_request("value is required"))?;
            if key != "queue_order" {
                return Err(ApiError::forbidden(
                    "Only queue_order is editable through MCP",
                ));
            }
            let raw = value
                .as_str()
                .ok_or_else(|| ApiError::bad_request("queue_order must be a string"))?;
            let normalized = QueueOrder::from_str_strict(raw)
                .map_err(ApiError::bad_request)?
                .as_str();
            state.db.set_setting(key, &json!(normalized)).await?;
            state.workers.notify_work();
            Ok(json!({ "updated": true, "key": key, "value": normalized }))
        }
        "helm_create_sample" => {
            let file_id = args["fileId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ApiError::bad_request("fileId is required"))?;
            let duration = args["durationSecs"].as_f64();
            let start = args["startSecs"].as_f64();
            let res =
                crate::sample::generate_sample_for_file(state, file_id, duration, start).await?;
            Ok(serde_json::to_value(res).unwrap_or(Value::Null))
        }
        "helm_cancel_job" => {
            let job_id = args["jobId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ApiError::bad_request("jobId is required"))?;
            let cancelled = state.workers.cancel_job(job_id).await;
            Ok(json!({ "jobId": job_id, "cancelled": cancelled }))
        }
        "helm_delete_file" => {
            let id = args["fileId"]
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or_else(|| ApiError::bad_request("Missing target ID"))?;
            let Json(result) =
                crate::delete_file(State(state.clone()), axum::extract::Path(id.to_owned()))
                    .await?;
            Ok(json!(result))
        }
        "helm_delete_library" => {
            let id = args["libraryId"]
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or_else(|| ApiError::bad_request("Missing target ID"))?;
            let Json(result) =
                crate::delete_library(State(state.clone()), axum::extract::Path(id.to_owned()))
                    .await?;
            Ok(json!(result))
        }
        "helm_db_export" => {
            let req: crate::diagnostics::DbExportRequest = serde_json::from_value(args.clone())
                .map_err(|e| ApiError::bad_request(format!("Invalid db export args: {e}")))?;
            let Json(val) =
                crate::diagnostics::db_export_readonly(State(state.clone()), Json(req)).await?;
            Ok(val)
        }
        "helm_system_debug" => {
            if let Some(cat) = args["category"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let Json(val) = crate::diagnostics::get_system_debug_category(
                    State(state.clone()),
                    axum::extract::Path(cat.to_string()),
                )
                .await?;
                Ok(val)
            } else {
                let Json(val) = crate::diagnostics::get_system_debug(State(state.clone())).await?;
                Ok(val)
            }
        }
        other => Err(ApiError::not_found(format!("Unknown MCP tool '{other}'"))),
    }
}

/// `POST /api/v1/mcp` and `POST /api/v2/mcp` — JSON-RPC 2.0 MCP HTTP endpoint
pub async fn handle_mcp_rpc(
    State(state): State<AppState>,
    identity: Option<Extension<AuthIdentity>>,
    Json(req): Json<JsonRpcRequest>,
) -> Response {
    let cfg = match load_effective_settings(&state).await {
        Ok(c) => c,
        Err(e) => return rpc_err(e.0, req.id, -32603, e.1),
    };
    if !cfg.enabled {
        return rpc_err(
            StatusCode::FORBIDDEN,
            req.id,
            -32001,
            "MCP server is disabled on this Helm instance",
        );
    }

    if req.jsonrpc.as_deref() != Some("2.0") {
        return rpc_err(
            StatusCode::BAD_REQUEST,
            req.id,
            -32600,
            "Expected JSON-RPC 2.0",
        );
    }
    if req.id.is_null() && req.method.starts_with("notifications/") {
        return StatusCode::ACCEPTED.into_response();
    }
    let perms = caller_effective_permissions(&cfg, identity.as_ref().map(|e| &e.0));

    match req.method.as_str() {
        "initialize" => rpc_ok(
            req.id,
            json!({
                "protocolVersion": match req.params["protocolVersion"].as_str() {
                    Some("2024-11-05") => "2024-11-05",
                    Some("2025-03-26") => "2025-03-26",
                    _ => "2025-06-18"
                },
                "capabilities": {
                    "tools": { "listChanged": false }
                },
                "serverInfo": {
                    "name": "helm",
                    "version": state.version,
                },
                "permissions": {
                    "read": perms.allow_read,
                    "write": perms.allow_write,
                    "destructive": perms.allow_destructive,
                    "variables": perms.allow_variables,
                    "rawApi": perms.allow_raw_api,
                }
            }),
        ),
        "notifications/initialized" | "ping" => rpc_ok(req.id, json!({})),
        "tools/list" => {
            let tools: Vec<Value> = TOOL_CATALOG
                .iter()
                .filter(|t| tool_permitted(t, perms, identity.as_ref().map(|v| &v.0)))
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "inputSchema": (t.input_schema)(),
                        "annotations": {
                            "category": t.category.as_str(),
                            "readOnlyHint": t.category == McpToolCategory::Read,
                            "destructiveHint": t.category == McpToolCategory::Destructive,
                        }
                    })
                })
                .collect();
            rpc_ok(req.id, json!({ "tools": tools }))
        }
        "tools/call" => {
            let Some(name) = req.params["name"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return rpc_err(
                    StatusCode::OK,
                    req.id,
                    -32602,
                    "tools/call requires params.name",
                );
            };
            let Some(tool) = TOOL_CATALOG.iter().find(|t| t.name == name) else {
                return rpc_err(
                    StatusCode::OK,
                    req.id,
                    -32601,
                    format!("Unknown MCP tool '{name}'"),
                );
            };
            if !tool_permitted(tool, perms, identity.as_ref().map(|v| &v.0)) {
                return rpc_err(
                    StatusCode::OK,
                    req.id,
                    -32003,
                    format!(
                        "Permission denied: tool '{}' requires '{}' MCP permission",
                        tool.name,
                        tool.category.as_str()
                    ),
                );
            }
            let args = req
                .params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match execute_tool(&state, tool.name, &args, perms).await {
                Ok(mut data) => {
                    if !perms.allow_variables && name != "helm_get_variables" {
                        hide_variable_values(&mut data);
                    }
                    rpc_ok(req.id, tool_text_result(data))
                }
                Err(ApiError(_, msg)) => rpc_ok(
                    req.id,
                    json!({
                        "content": [{ "type": "text", "text": msg }],
                        "isError": true,
                    }),
                ),
            }
        }
        other => rpc_err(
            StatusCode::OK,
            req.id,
            -32601,
            format!("Unsupported MCP method '{other}'"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use helm_db::{hash_secret_token, Database};
    use helm_worker::WorkerManager;
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::time::Instant;
    use tempfile::TempDir;
    use tokio::sync::broadcast;
    use tower::ServiceExt;

    async fn build_state(
        dir: &TempDir,
        mcp_token: Option<&str>,
        mcp_locks: McpEnvLocks,
    ) -> AppState {
        let db = Database::connect(&dir.path().join("helm.db"))
            .await
            .unwrap();
        let (events, _) = broadcast::channel(64);
        let workers = WorkerManager::new(
            db.clone(),
            events.clone(),
            dir.path().to_path_buf(),
            "0.1.0-test".into(),
        )
        .await
        .unwrap();
        let watchers = crate::scanner::FolderWatchManager::new(
            db.clone(),
            events.clone(),
            Arc::new(|| {}),
            workers.clone(),
        );
        let mut runtime = crate::auth::AuthRuntime::default();
        runtime.mcp_token_hash = mcp_token.map(hash_secret_token);
        runtime.mcp_env_locks = mcp_locks;
        AppState {
            runtime: crate::runtime::RuntimeContext::for_tests(dir.path()),
            db,
            workers,
            watchers,
            events,
            data_dir: dir.path().to_path_buf(),
            web_dir: None,
            started_at: Instant::now(),
            version: "0.1.0-test".into(),
            login_limiter: crate::auth::LoginRateLimiter::default(),
            backups: crate::BackupCoordinator::default(),
            oidc_states: crate::oidc::OidcStateStore::default(),
            auth_runtime: runtime,
        }
    }

    async fn rpc_call(
        app: &axum::Router,
        key: Option<&str>,
        payload: Value,
    ) -> (StatusCode, Value) {
        let mut builder = Request::builder()
            .method("POST")
            .uri("/api/v1/mcp")
            .header("content-type", "application/json");
        if let Some(k) = key {
            builder = builder.header("x-api-key", k);
        }
        let resp = app
            .clone()
            .oneshot(builder.body(Body::from(payload.to_string())).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, val)
    }

    #[tokio::test]
    async fn mcp_permission_gates_and_variable_redaction() {
        let dir = TempDir::new().unwrap();
        let state = build_state(&dir, None, McpEnvLocks::default()).await;
        let mut vars = BTreeMap::new();
        vars.insert(
            "SECRET_PLACEHOLDER".to_string(),
            "super-secret-value-123".to_string(),
        );
        state.db.set_global_variables(vars).await.unwrap();

        let app = crate::build_router(state.clone());

        // Disabled by default
        let (st, body) = rpc_call(
            &app,
            None,
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        assert_eq!(body["error"]["code"], -32001);

        // Enable MCP (read-only by default)
        let put = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/v1/mcp/settings")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"enabled":true}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(put.status(), StatusCode::OK);

        // initialize & tools/list show ONLY read tools
        let (st, init_body) = rpc_call(
            &app,
            None,
            json!({"jsonrpc": "2.0", "id": 2, "method": "initialize"}),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(init_body["result"]["serverInfo"]["name"], "helm");

        let (st, list_body) = rpc_call(
            &app,
            None,
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let names: Vec<&str> = list_body["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(names.contains(&"helm_list_jobs"));
        assert!(names.contains(&"helm_get_variables"));
        assert!(!names.contains(&"helm_update_setting"));
        assert!(!names.contains(&"helm_delete_file"));
        assert!(!names.contains(&"helm_db_export"));

        // Variables are redacted by default
        let (st, var_body) = rpc_call(
            &app,
            None,
            json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "helm_get_variables", "arguments": {}}}),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(var_body["result"]["structuredContent"]["redacted"], true);
        assert_eq!(
            var_body["result"]["structuredContent"]["variables"]["SECRET_PLACEHOLDER"],
            "[REDACTED]"
        );

        // Write / destructive / raw calls are blocked with -32003
        for tool in ["helm_update_setting", "helm_delete_file", "helm_db_export"] {
            let (_, err_body) = rpc_call(
                &app,
                None,
                json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": tool, "arguments": {}}}),
            )
            .await;
            assert_eq!(
                err_body["error"]["code"], -32003,
                "expected -32003 for {tool}"
            );
        }

        let (_,settings)=rpc_call(&app,None,json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"helm_get_settings"}})).await;
        assert!(!settings.to_string().contains("super-secret-value-123"));

        // Enable write & variables, keep destructive/raw off
        let put2 = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/v1/mcp/settings")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"allowWrite":true,"allowVariables":true}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(put2.status(), StatusCode::OK);

        for (name, arguments) in [
            (
                "helm_update_setting",
                json!({"key":"auth_enabled","value":false}),
            ),
            (
                "helm_scan_library",
                json!({"libraryId":"test","fresh":true}),
            ),
        ] {
            let (_, response) = rpc_call(
                &app, None,
                json!({"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":name,"arguments":arguments}}),
            ).await;
            assert_eq!(response["result"]["isError"], true);
        }

        // Variables now unredacted
        let (_, var_body2) = rpc_call(
            &app,
            None,
            json!({"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "helm_get_variables", "arguments": {}}}),
        )
        .await;
        assert_eq!(var_body2["result"]["structuredContent"]["redacted"], false);
        assert_eq!(
            var_body2["result"]["structuredContent"]["variables"]["SECRET_PLACEHOLDER"],
            "super-secret-value-123"
        );

        // Non-destructive write now succeeds
        let (_, write_body) = rpc_call(
            &app,
            None,
            json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {
                    "name": "helm_update_setting",
                    "arguments": { "key": "queue_order", "value": "newest_first" }
                }
            }),
        )
        .await;
        assert_eq!(write_body["result"]["structuredContent"]["updated"], true);

        // Destructive & raw still blocked
        let (_, dest_err) = rpc_call(
            &app,
            None,
            json!({"jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": {"name": "helm_delete_file", "arguments": {"fileId": "x"}}}),
        )
        .await;
        assert_eq!(dest_err["error"]["code"], -32003);
    }

    #[tokio::test]
    async fn mcp_token_isolation_and_env_locks_persist_across_restart() {
        let dir = TempDir::new().unwrap();
        let mcp_token = "hlm_mcp_isolated_token_9876543210";
        let locks = McpEnvLocks {
            enabled: Some(true),
            permissions: Some(parse_env_permissions("read").unwrap()),
        };
        let state = build_state(&dir, Some(mcp_token), locks.clone()).await;

        // Even before auth is enabled, MCP token cannot initialize admin credentials
        let app = crate::build_router(state.clone());
        let setup_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/auth/setup")
                    .header("content-type", "application/json")
                    .header("x-api-key", mcp_token)
                    .body(Body::from(
                        r#"{"username":"admin","password":"password1234"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(setup_resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(state.db.count_users().await.unwrap(), 0);

        // Enable auth and create admin + read keys
        state.db.set_auth_enabled(true).await.unwrap();
        let admin_key = state
            .db
            .create_api_key(
                helm_core::CreateApiKeyRequest {
                    name: "admin-key".into(),
                    scope: ApiKeyScope::Admin,
                    expires_in_days: None,
                },
                None,
            )
            .await
            .unwrap()
            .api_key;
        let read_key = state
            .db
            .create_api_key(
                helm_core::CreateApiKeyRequest {
                    name: "read-key".into(),
                    scope: ApiKeyScope::Read,
                    expires_in_days: None,
                },
                None,
            )
            .await
            .unwrap()
            .api_key;

        for uri in [
            "/api/v2/admin/mcp-settings",
            "/api/v2/get-db-statuses",
            "/api/v2/cruddb",
        ] {
            let write_key = state
                .db
                .create_api_key(
                    helm_core::CreateApiKeyRequest {
                        name: uri.into(),
                        scope: ApiKeyScope::Write,
                        expires_in_days: None,
                    },
                    None,
                )
                .await
                .unwrap()
                .api_key;
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(uri)
                        .header("x-api-key", write_key)
                        .header("content-type", "application/json")
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{uri}");
        }

        // MCP token can call POST /api/v1/mcp and GET /api/v1/mcp/settings
        let (st, list_body) = rpc_call(
            &app,
            Some(mcp_token),
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert!(list_body["result"]["tools"].as_array().unwrap().len() >= 8);

        // MCP token is rejected on non-MCP admin endpoints and PUT /api/v1/mcp/settings
        for (method, uri) in [
            ("GET", "/api/v1/auth/users"),
            ("GET", "/api/v1/system/backups"),
            ("PUT", "/api/v1/mcp/settings"),
        ] {
            let r = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(uri)
                        .header("x-api-key", mcp_token)
                        .header("content-type", "application/json")
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                r.status(),
                StatusCode::FORBIDDEN,
                "MCP token should be rejected on {method} {uri}"
            );
        }

        // Read API key can also call read-only MCP tools
        let (st_read, _) = rpc_call(
            &app,
            Some(&read_key),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "helm_list_jobs", "arguments": {}}}),
        )
        .await;
        assert_eq!(st_read, StatusCode::OK);

        // Admin cannot override env-locked enabled or permissions -> 409 Conflict
        let lock_err1 = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/v1/mcp/settings")
                    .header("x-api-key", &admin_key)
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"enabled":false}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(lock_err1.status(), StatusCode::CONFLICT);

        let lock_err2 = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/v1/mcp/settings")
                    .header("x-api-key", &admin_key)
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"allowWrite":true}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(lock_err2.status(), StatusCode::CONFLICT);

        // Simulate restart: new AppState on same DB with same env locks still enforces read-only
        let restarted = build_state(&dir, Some(mcp_token), locks).await;
        let restarted_app = crate::build_router(restarted);
        let settings_resp = restarted_app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/mcp/settings")
                    .header("x-api-key", mcp_token)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(settings_resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(settings_resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let view: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(view["enabled"], true);
        assert_eq!(view["allowRead"], true);
        assert_eq!(view["allowWrite"], false);
        assert_eq!(view["locks"]["enabled"], true);
        assert_eq!(view["locks"]["permissions"], true);
    }
}
