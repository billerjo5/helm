use axum::extract::State;
use axum::http::header::CONTENT_TYPE;
use axum::response::{Html, IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use crate::AppState;

/// Serve the OpenAPI 3.1.0 specification for Helm's `/api/v1` surface.
pub async fn get_openapi_spec(State(state): State<AppState>) -> Json<Value> {
    let mut spec = build_openapi_spec(&state.version);
    spec["servers"][0]["url"] = json!(format!("{}/api/v1", state.runtime.base_path));
    Json(spec)
}

pub fn build_openapi_spec(version: &str) -> Value {
    let mut doc: Value =
        serde_json::from_str(OPENAPI_SPEC_JSON).expect("embedded OpenAPI 3.1 JSON must be valid");
    if let Some(info) = doc.get_mut("info").and_then(|v| v.as_object_mut()) {
        info.insert("version".to_string(), json!(version));
    }
    doc
}

const OPENAPI_SPEC_JSON: &str = r#"{
  "openapi": "3.1.0",
  "info": {
    "title": "Helm Media Ops Engine API",
    "version": "0.1.0",
    "description": "REST API for Helm media transcoding, health checking, Flow automation, distributed worker nodes, backups, and access control. Authenticate via the HttpOnly `helm_session` cookie or `X-Api-Key` / `Authorization: Bearer` header."
  },
  "servers": [
    { "url": "/api/v1", "description": "Current Helm server instance" }
  ],
  "components": {
    "securitySchemes": {
      "cookieAuth": {
        "type": "apiKey",
        "in": "cookie",
        "name": "helm_session",
        "description": "HttpOnly SameSite=Lax browser session cookie issued by /auth/login or SSO callback."
      },
      "apiKeyAuth": {
        "type": "apiKey",
        "in": "header",
        "name": "X-Api-Key",
        "description": "Scoped API key (`read`, `write`, or `admin`). Also accepted via `Authorization: Bearer <key>`."
      }
    }
  },
  "security": [
    { "cookieAuth": [] },
    { "apiKeyAuth": [] }
  ],
  "paths": {
    "/auth/status": {
      "get": {
        "tags": ["Auth & SSO"],
        "summary": "Get authentication status, current identity, auth method, and enabled SSO providers",
        "security": [],
        "responses": { "200": { "description": "Authentication status and public SSO catalog" } }
      }
    },
    "/auth/verify": {
      "get": {
        "tags": ["Auth & SSO"],
        "summary": "Verify active session cookie or API key credential",
        "responses": {
          "200": { "description": "Credential is valid; returns identity, authMethod, and scope" },
          "401": { "description": "Missing, expired, or invalid credential" }
        }
      }
    },
    "/auth/setup": {
      "post": {
        "tags": ["Auth & SSO"],
        "summary": "Bootstrap the initial local administrator account (when zero users exist)",
        "security": [],
        "requestBody": {
          "content": {
            "application/json": {
              "example": { "username": "admin", "password": "change-me-1234" }
            }
          }
        },
        "responses": { "200": { "description": "Initial administrator created and signed in" } }
      }
    },
    "/auth/login": {
      "post": {
        "tags": ["Auth & SSO"],
        "summary": "Sign in with a local username and password",
        "security": [],
        "requestBody": {
          "content": {
            "application/json": {
              "example": { "username": "admin", "password": "your-password" }
            }
          }
        },
        "responses": { "200": { "description": "Session cookie set" }, "401": { "description": "Invalid credentials" } }
      }
    },
    "/auth/logout": {
      "post": {
        "tags": ["Auth & SSO"],
        "summary": "Revoke current session and clear session cookie",
        "responses": { "200": { "description": "Signed out" } }
      }
    },
    "/auth/change-password": {
      "post": {
        "tags": ["Auth & SSO"],
        "summary": "Change the signed-in user's own password (revokes other sessions and clears temporary password requirement)",
        "requestBody": {
          "content": {
            "application/json": {
              "example": { "currentPassword": "old-password", "newPassword": "new-password-123" }
            }
          }
        },
        "responses": { "200": { "description": "Password updated" } }
      }
    },
    "/auth/me/login-methods": {
      "get": {
        "tags": ["Auth & SSO"],
        "summary": "Inspect the signed-in user's active local password and linked SSO methods",
        "responses": { "200": { "description": "UserLoginMethodsView" } }
      }
    },
    "/auth/password-login/disable": {
      "post": {
        "tags": ["Auth & SSO"],
        "summary": "Disable local password sign-in on the signed-in account (requires at least one linked SSO provider)",
        "responses": { "200": { "description": "Updated login methods" }, "409": { "description": "Protected last login method or last local admin" } }
      }
    },
    "/auth/password-login/enable": {
      "post": {
        "tags": ["Auth & SSO"],
        "summary": "Re-enable local password sign-in on the signed-in account (blocked for SSO-only accounts)",
        "requestBody": {
          "content": {
            "application/json": {
              "example": { "newPassword": "new-local-password-123" }
            }
          }
        },
        "responses": { "200": { "description": "Updated login methods" }, "403": { "description": "Account is restricted to SSO-only" } }
      }
    },
    "/auth/sso/providers/public": {
      "get": {
        "tags": ["Auth & SSO"],
        "summary": "List public SSO providers enabled for new sign-ins",
        "security": [],
        "responses": { "200": { "description": "Public SSO provider list" } }
      }
    },
    "/auth/sso/providers": {
      "get": {
        "tags": ["Auth & SSO"],
        "summary": "List all configured SSO providers (admin only; secrets redacted)",
        "responses": { "200": { "description": "Array of SsoProviderView" }, "403": { "description": "Admin role required" } }
      }
    },
    "/auth/sso/providers/{provider}": {
      "put": {
        "tags": ["Auth & SSO"],
        "summary": "Update a named SSO provider (google, entra, github, oidc; admin only)",
        "parameters": [
          { "name": "provider", "in": "path", "required": true, "schema": { "type": "string", "example": "google" } }
        ],
        "requestBody": {
          "content": {
            "application/json": {
              "example": { "enabled": true, "allowNewSignins": true, "clientId": "my-client-id" }
            }
          }
        },
        "responses": { "200": { "description": "Updated SsoProviderView" }, "409": { "description": "Environment-managed provider is read-only" } }
      }
    },
    "/auth/sso/providers/google/import-json": {
      "post": {
        "tags": ["Auth & SSO"],
        "summary": "Import Google OAuth client JSON and validate callback URL match (admin only)",
        "responses": { "200": { "description": "GoogleOAuthImportResponse with callback validation warnings" } }
      }
    },
    "/auth/sso/{provider}/login": {
      "get": {
        "tags": ["Auth & SSO"],
        "summary": "Begin browser SSO sign-in redirect for a named provider",
        "security": [],
        "parameters": [
          { "name": "provider", "in": "path", "required": true, "schema": { "type": "string", "example": "github" } }
        ],
        "responses": { "302": { "description": "Redirect to identity provider" } }
      },
      "post": {
        "tags": ["Auth & SSO"],
        "summary": "Begin SSO sign-in and return authorizationUrl JSON + state cookie",
        "security": [],
        "parameters": [
          { "name": "provider", "in": "path", "required": true, "schema": { "type": "string", "example": "github" } }
        ],
        "responses": { "200": { "description": "Authorization URL JSON" } }
      }
    },
    "/auth/sso/{provider}/link": {
      "post": {
        "tags": ["Auth & SSO"],
        "summary": "Begin interactive SSO provider linking on the signed-in account",
        "parameters": [
          { "name": "provider", "in": "path", "required": true, "schema": { "type": "string", "example": "github" } }
        ],
        "responses": { "200": { "description": "Authorization URL JSON" } }
      }
    },
    "/auth/sso/{provider}/unlink": {
      "post": {
        "tags": ["Auth & SSO"],
        "summary": "Detach a linked SSO provider from the signed-in account (protects last login method)",
        "parameters": [
          { "name": "provider", "in": "path", "required": true, "schema": { "type": "string", "example": "github" } }
        ],
        "responses": { "200": { "description": "Updated UserLoginMethodsView" }, "409": { "description": "Cannot unlink last remaining login method" } }
      }
    },
    "/auth/oidc/config": {
      "get": {
        "tags": ["Auth & SSO"],
        "summary": "Get legacy single-OIDC configuration (admin only; secret redacted)",
        "responses": { "200": { "description": "OidcConfigView" } }
      },
      "put": {
        "tags": ["Auth & SSO"],
        "summary": "Update legacy single-OIDC configuration (admin only)",
        "responses": { "200": { "description": "Updated OidcConfigView" } }
      }
    },
    "/auth/users": {
      "get": {
        "tags": ["Users & API Keys"],
        "summary": "List all user accounts (admin only)",
        "responses": { "200": { "description": "Array of UserRecord" } }
      },
      "post": {
        "tags": ["Users & API Keys"],
        "summary": "Create a local or SSO-only user account (admin only)",
        "responses": { "200": { "description": "Created UserRecord" } }
      }
    },
    "/auth/users/{id}": {
      "get": {
        "tags": ["Users & API Keys"],
        "summary": "Get one user account (admin only)",
        "parameters": [{ "name": "id", "in": "path", "required": true, "schema": { "type": "string" } }],
        "responses": { "200": { "description": "UserRecord" } }
      },
      "patch": {
        "tags": ["Users & API Keys"],
        "summary": "Change a user's role and revoke active sessions (admin only)",
        "parameters": [{ "name": "id", "in": "path", "required": true, "schema": { "type": "string" } }],
        "responses": { "200": { "description": "Updated UserRecord" } }
      },
      "delete": {
        "tags": ["Users & API Keys"],
        "summary": "Delete a user account (admin only; protects last admin)",
        "parameters": [{ "name": "id", "in": "path", "required": true, "schema": { "type": "string" } }],
        "responses": { "200": { "description": "Deleted" } }
      }
    },
    "/auth/users/{id}/reset-password": {
      "post": {
        "tags": ["Users & API Keys"],
        "summary": "Issue a one-time temporary password for a user and revoke sessions (admin only)",
        "parameters": [{ "name": "id", "in": "path", "required": true, "schema": { "type": "string" } }],
        "responses": { "200": { "description": "ResetUserPasswordResponse (shown once)" } }
      }
    },
    "/auth/users/{id}/login-methods": {
      "get": {
        "tags": ["Users & API Keys"],
        "summary": "Inspect a user's sign-in methods and pending SSO assignments (admin only)",
        "parameters": [{ "name": "id", "in": "path", "required": true, "schema": { "type": "string" } }],
        "responses": { "200": { "description": "Login methods summary" } }
      },
      "put": {
        "tags": ["Users & API Keys"],
        "summary": "Manage a user's local password policy, SSO-only restriction, and provider email assignments (admin only)",
        "parameters": [{ "name": "id", "in": "path", "required": true, "schema": { "type": "string" } }],
        "responses": { "200": { "description": "Updated UserLoginMethodsView" } }
      }
    },
    "/auth/api-keys": {
      "get": {
        "tags": ["Users & API Keys"],
        "summary": "List API keys (admin only; key material is never returned after creation)",
        "responses": { "200": { "description": "Array of ApiKeyRecord" } }
      },
      "post": {
        "tags": ["Users & API Keys"],
        "summary": "Create a scoped API key (admin only; raw secret returned once)",
        "responses": { "200": { "description": "CreateApiKeyResponse" } }
      }
    },
    "/auth/api-keys/{id}": {
      "patch": {
        "tags": ["Users & API Keys"],
        "summary": "Rename an API key label without rotating the secret (admin only)",
        "parameters": [{ "name": "id", "in": "path", "required": true, "schema": { "type": "string" } }],
        "responses": { "200": { "description": "Updated ApiKeyRecord" } }
      },
      "delete": {
        "tags": ["Users & API Keys"],
        "summary": "Revoke and delete an API key (admin only)",
        "parameters": [{ "name": "id", "in": "path", "required": true, "schema": { "type": "string" } }],
        "responses": { "200": { "description": "Deleted" } }
      }
    },
    "/tdarr/status": {
      "get": {
        "tags":["Tdarr migration"], "summary":"Check local backup discovery and list recent import receipts (admin)",
        "responses":{"200":{"description":"Availability and latest 50 batches"}}
      }
    },
    "/tdarr/preview": {
      "post": {
        "tags":["Tdarr migration"], "summary":"Preview library settings without importing (admin)",
        "requestBody":{"required":true,"content":{"application/json":{"schema":{"type":"object","required":["source"],"properties":{"source":{"enum":["local","upload","server"]},"data":{"type":"string","description":"Base64 ZIP or JSON, required for upload"}}}}}},
        "responses":{"200":{"description":"Compatibility details and 15-minute preview token"},"400":{"description":"Invalid or inaccessible source"}}
      }
    },
    "/tdarr/apply": {
      "post": {
        "tags":["Tdarr migration"], "summary":"Atomically import selected libraries paused with manual review (admin)",
        "requestBody":{"required":true,"content":{"application/json":{"schema":{"type":"object","required":["token","items"],"properties":{"token":{"type":"string"},"items":{"type":"array","items":{"type":"object","required":["id","sourcePaths","cacheDir"],"properties":{"id":{"type":"string"},"sourcePaths":{"type":"array","items":{"type":"string"}},"cacheDir":{"type":"string"},"outputDir":{"type":["string","null"]},"settingsOnly":{"type":"boolean"}}}}}}}}},
        "responses":{"200":{"description":"Import receipt"},"409":{"description":"Duplicate or stale preview"}}
      }
    },
    "/tdarr/undo": {
      "post": {
        "tags":["Tdarr migration"], "summary":"Undo an untouched batch (admin)",
        "requestBody":{"required":true,"content":{"application/json":{"schema":{"type":"object","required":["id"],"properties":{"id":{"type":"string"}}}}}},
        "responses":{"200":{"description":"Undo receipt"},"409":{"description":"Modified or missing batch"}}
      }
    },
    "/dashboard": {
      "get": {
        "tags": ["Dashboard & Analytics"],
        "summary": "Get live queue counters, active jobs, online nodes, and net space savings",
        "responses": { "200": { "description": "DashboardSummary" } }
      }
    },
    "/analytics": {
      "get": {
        "tags": ["Dashboard & Analytics"],
        "summary": "Get historical throughput, codec distributions, and space savings",
        "parameters": [
          { "name": "range", "in": "query", "schema": { "type": "string", "default": "30d" } },
          { "name": "libraryId", "in": "query", "schema": { "type": "string" } }
        ],
        "responses": { "200": { "description": "AnalyticsSummary" } }
      }
    },
    "/stats/query": {
      "get": {
        "tags": ["Dashboard & Analytics"],
        "summary": "Compare finished job attempts with the previous period",
        "parameters": [
          { "name": "range", "in": "query", "schema": { "type": "string", "enum": ["1h","24h","3d","7d","30d","90d","180d","365d"], "default": "24h" } },
          { "name": "groupBy", "in": "query", "schema": { "type": "string", "enum": ["node","library","jobType","source","script","outcome","workerSlot","hour","day","week","month"], "default": "node" } },
          { "name": "libraryId", "in": "query", "schema": { "type": "string" } },
          { "name": "nodeId", "in": "query", "schema": { "type": "string" } },
          { "name": "jobType", "in": "query", "schema": { "type": "string", "enum": ["transcode","health_check"] } },
          { "name": "source", "in": "query", "schema": { "type": "string", "enum": ["standard","automation","all"], "default": "standard" } },
          { "name": "script", "in": "query", "description": "Script plugin launch evidence. Older jobs are unrecorded.", "schema": { "type": "string", "enum": ["recorded","unrecorded"] } },
          { "name": "limit", "in": "query", "schema": { "type": "integer", "minimum": 1, "maximum": 200, "default": 20 } }
        ],
        "responses": {
          "200": { "description": "Current and previous totals, current groups and truncation flag. Script jobs can overlap standard and automation counts." },
          "400": { "description": "Invalid filter or grouping" }
        }
      }
    },
    "/stats/space-saved": {
      "get": {
        "tags": ["Dashboard & Analytics"],
        "summary": "Query committed storage savings and growth ledger",
        "parameters": [
          { "name": "range", "in": "query", "schema": { "type": "string", "default": "all" } }
        ],
        "responses": { "200": { "description": "StorageReport" } }
      }
    },
    "/libraries": {
      "get": {
        "tags": ["Libraries"],
        "summary": "List all configured libraries",
        "responses": { "200": { "description": "Array of Library" } }
      },
      "post": {
        "tags": ["Libraries"],
        "summary": "Create a new library (operator/admin)",
        "responses": { "200": { "description": "Created Library" } }
      }
    },
    "/files": {
      "get": {
        "tags": ["Files & Jobs"],
        "summary": "Query indexed media files with filters and pagination",
        "parameters": [
          { "name": "limit", "in": "query", "schema": { "type": "integer", "default": 25 } },
          { "name": "status", "in": "query", "schema": { "type": "string" } }
        ],
        "responses": { "200": { "description": "PagedResult<MediaFile>" } }
      }
    },
    "/jobs": {
      "get": {
        "tags": ["Files & Jobs"],
        "summary": "List recent and active transcode / health-check jobs",
        "parameters": [
          { "name": "limit", "in": "query", "schema": { "type": "integer", "default": 50 } }
        ],
        "responses": { "200": { "description": "Array of Job" } }
      }
    },
    "/jobs/search-logs": {
      "get": {
        "tags": ["Files & Jobs"],
        "summary": "Search retained job reports and metadata",
        "parameters": [
          { "name": "q", "in": "query", "required": true, "schema": { "type": "string", "example": "ffmpeg" } },
          { "name": "limit", "in": "query", "schema": { "type": "integer", "default": 20 } }
        ],
        "responses": { "200": { "description": "JobLogSearchResponse" } }
      }
    },
    "/flows": {
      "get": {
        "tags": ["Flows & Nodes"],
        "summary": "List configured processing Flows",
        "responses": { "200": { "description": "Array of FlowRecord" } }
      }
    },
    "/nodes": {
      "get": {
        "tags": ["Flows & Nodes"],
        "summary": "List embedded and remote worker nodes",
        "responses": { "200": { "description": "Array of NodeRecord" } }
      }
    },
    "/nodes/tokens": {
      "get": {
        "tags": ["Flows & Nodes"],
        "summary": "List node enrollment tokens (admin only)",
        "responses": { "200": { "description": "Array of EnrollmentTokenRecord" }, "403": { "description": "Admin role required" } }
      }
    },
    "/system/capabilities": {
      "get": {
        "tags": ["System & Backups"],
        "summary": "Inspect host media tools and verified GPU encoders",
        "responses": { "200": { "description": "NodeCapabilities" } }
      }
    },
    "/files/{id}/sample": {
      "post": {
        "tags": ["Files & Queues"],
        "summary": "Generate a short FFmpeg sample clip from a scanned file while leaving the original untouched",
        "parameters": [
          { "name": "id", "in": "path", "required": true, "schema": { "type": "string" } }
        ],
        "requestBody": {
          "content": {
            "application/json": {
              "example": { "durationSecs": 30, "startSecs": 0 }
            }
          }
        },
        "responses": { "200": { "description": "SampleClipResponse with samplePath, actualDurationSecs, and sourceIntact" } }
      }
    },
    "/mcp": {
      "post": {
        "tags": ["Assistant MCP"],
        "summary": "JSON-RPC 2.0 MCP HTTP endpoint (initialize, tools/list, tools/call filtered by effective MCP policy)",
        "requestBody": {
          "content": {
            "application/json": {
              "example": { "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} }
            }
          }
        },
        "responses": { "200": { "description": "JSON-RPC 2.0 response" }, "403": { "description": "MCP server is disabled" } }
      }
    },
    "/mcp/settings": {
      "get": {
        "tags": ["Assistant MCP"],
        "summary": "Read effective MCP settings, environment locks, and permitted tool catalog",
        "responses": { "200": { "description": "McpSettingsView" } }
      },
      "put": {
        "tags": ["Assistant MCP"],
        "summary": "Update MCP availability and permission gates (admin only; returns 409 if environment-locked)",
        "requestBody": {
          "content": {
            "application/json": {
              "example": { "enabled": true, "allowRead": true, "allowWrite": false, "allowDestructive": false, "allowVariables": false, "allowRawApi": false }
            }
          }
        },
        "responses": { "200": { "description": "Updated McpSettingsView" }, "409": { "description": "Locked by HELM_MCP_ENABLED or HELM_MCP_PERMISSIONS" } }
      }
    },
    "/servers": {
      "get": {
        "tags": ["Multi-Server Monitoring"],
        "summary": "List configured remote Helm server connections (credentials masked)",
        "responses": { "200": { "description": "Array of RemoteServerView" } }
      },
      "post": {
        "tags": ["Multi-Server Monitoring"],
        "summary": "Add a remote Helm server connection (admin only)",
        "requestBody": {
          "content": {
            "application/json": {
              "example": { "name": "Backup NAS", "url": "http://192.168.1.50:8484", "apiKey": "hlm_key_..." }
            }
          }
        },
        "responses": { "200": { "description": "Created RemoteServerView" } }
      }
    },
    "/servers/{id}": {
      "delete": {
        "tags": ["Multi-Server Monitoring"],
        "summary": "Remove a configured remote Helm server connection (admin only)",
        "parameters": [
          { "name": "id", "in": "path", "required": true, "schema": { "type": "string" } }
        ],
        "responses": { "200": { "description": "Deleted" } }
      }
    },
    "/servers/summary": {
      "get": {
        "tags": ["Multi-Server Monitoring"],
        "summary": "Aggregate live status, version, nodes, active jobs, and queues across local and remote Helm servers",
        "responses": { "200": { "description": "MultiServerSummaryResponse" } }
      }
    },
    "/system/time": {
      "get": {
        "tags": ["System & Backups"],
        "summary": "Get server UTC/local clock, timezone, and active schedule slot",
        "responses": { "200": { "description": "Server time payload" } }
      }
    },
    "/system/db-status": {
      "get": {
        "tags": ["System & Backups"],
        "summary": "Inspect SQLite database health and table counts (admin only)",
        "responses": { "200": { "description": "Database status report" } }
      }
    },
    "/system/db-export": {
      "post": {
        "tags": ["System & Backups"],
        "summary": "Safe read-only database collection export (admin only; secrets excluded)",
        "requestBody": {
          "content": {
            "application/json": {
              "example": { "collection": "libraries", "limit": 100, "offset": 0 }
            }
          }
        },
        "responses": { "200": { "description": "Collection records" } }
      }
    },
    "/system/debug": {
      "get": {
        "tags": ["System & Backups"],
        "summary": "Consolidated system diagnostics report with secrets redacted (admin only)",
        "responses": { "200": { "description": "Diagnostics report" } }
      }
    },
    "/system/backups": {
      "get": {
        "tags": ["System & Backups"],
        "summary": "List hot SQLite backups (admin only)",
        "responses": { "200": { "description": "Array of BackupRecord" }, "403": { "description": "Admin role required" } }
      }
    },
    "/system/onboarding": {
      "get": {
        "tags": ["System & Backups"],
        "summary": "Get first-run onboarding state, existing-data detection, and host readiness checks (admin or open mode)",
        "responses": { "200": { "description": "Onboarding status and readiness report" }, "403": { "description": "Admin role required" } }
      },
      "put": {
        "tags": ["System & Backups"],
        "summary": "Persist server-wide onboarding state (complete, skip, or reset)",
        "requestBody": {
          "content": {
            "application/json": {
              "example": { "action": "complete", "selectedPath": "fresh" }
            }
          }
        },
        "responses": { "200": { "description": "Updated onboarding status" }, "400": { "description": "Invalid action" }, "403": { "description": "Admin role required" } }
      }
    },
    "/system/onboarding/check-path": {
      "post": {
        "tags": ["System & Backups"],
        "summary": "Validate a candidate media source or cache directory on the server host (admin or open mode)",
        "requestBody": {
          "content": {
            "application/json": {
              "example": { "path": "/media/movies", "role": "source", "comparePath": "/cache/helm" }
            }
          }
        },
        "responses": { "200": { "description": "Path readability, writability, free space, and overlap diagnostics" }, "403": { "description": "Admin role required" } }
      }
    },
    "/openapi.json": {
      "get": {
        "tags": ["System & Backups"],
        "summary": "Download this OpenAPI 3.1.0 specification document",
        "responses": { "200": { "description": "OpenAPI JSON" } }
      }
    }
  }
}"#;

/// Self-contained interactive API explorer that uses the active browser `helm_session` cookie
/// (`credentials: 'same-origin'`) with zero external CDN dependencies.
pub async fn get_interactive_docs(State(state): State<AppState>) -> Response {
    let html = INTERACTIVE_DOCS_HTML.replace("/api/v1", &format!("{}/api/v1", state.runtime.base_path)).replace("__HELM_VERSION__", &state.version);
    let mut resp = Html(html).into_response();
    resp.headers_mut().insert(
        CONTENT_TYPE,
        axum::http::HeaderValue::from_static("text/html; charset=utf-8"),
    );
    resp
}

const INTERACTIVE_DOCS_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width,initial-scale=1" />
  <title>Helm Interactive API Documentation</title>
  <style>
    :root { color-scheme: dark; --bg: #0b1120; --panel: #111827; --inset: #0f172a; --border: #1e293b; --text: #e2e8f0; --muted: #94a3b8; --cyan: #22d3ee; --green: #34d399; --amber: #fbbf24; --rose: #fb7185; }
    * { box-sizing: border-box; }
    body { margin: 0; font-family: ui-sans-serif, system-ui, -apple-system, sans-serif; background: var(--bg); color: var(--text); font-size: 13px; }
    header { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 12px; padding: 14px 20px; border-bottom: 1px solid var(--border); background: var(--panel); position: sticky; top: 0; z-index: 10; }
    .brand { font-weight: 700; font-size: 15px; display: flex; align-items: center; gap: 8px; }
    .pill { display: inline-flex; align-items: center; gap: 6px; padding: 3px 9px; border-radius: 6px; border: 1px solid var(--border); background: var(--inset); font-family: ui-monospace, monospace; font-size: 11px; color: var(--cyan); }
    main { max-width: 1080px; margin: 0 auto; padding: 18px 20px 48px; }
    .toolbar { display: flex; flex-wrap: wrap; gap: 10px; margin-bottom: 16px; }
    input, textarea, select { background: var(--inset); border: 1px solid var(--border); color: var(--text); border-radius: 7px; padding: 7px 10px; font-size: 12px; font-family: ui-monospace, monospace; }
    input[type="search"] { flex: 1; min-width: 240px; font-family: inherit; }
    .tag-group { margin-bottom: 20px; }
    .tag-title { font-size: 12px; text-transform: uppercase; letter-spacing: 0.08em; color: var(--muted); margin: 0 0 8px; }
    .card { border: 1px solid var(--border); border-radius: 10px; background: var(--panel); margin-bottom: 8px; overflow: hidden; }
    .card-head { display: flex; align-items: center; gap: 10px; padding: 10px 14px; cursor: pointer; user-select: none; }
    .card-head:hover { background: rgba(34, 211, 238, 0.05); }
    .method { font-family: ui-monospace, monospace; font-size: 11px; font-weight: 700; padding: 2px 7px; border-radius: 5px; min-width: 58px; text-align: center; }
    .GET { background: rgba(34,211,238,0.15); color: var(--cyan); border: 1px solid rgba(34,211,238,0.35); }
    .POST { background: rgba(52,211,153,0.15); color: var(--green); border: 1px solid rgba(52,211,153,0.35); }
    .PUT, .PATCH { background: rgba(251,191,36,0.15); color: var(--amber); border: 1px solid rgba(251,191,36,0.35); }
    .DELETE { background: rgba(251,113,133,0.15); color: var(--rose); border: 1px solid rgba(251,113,133,0.35); }
    .path { font-family: ui-monospace, monospace; font-weight: 600; color: #f8fafc; }
    .summary { color: var(--muted); font-size: 12px; margin-left: auto; text-align: right; }
    .card-body { display: none; border-top: 1px solid var(--border); padding: 12px 14px; background: var(--inset); }
    .card.open .card-body { display: block; }
    .row { display: flex; flex-wrap: wrap; gap: 8px; align-items: center; margin-bottom: 10px; }
    button { cursor: pointer; border-radius: 7px; border: 1px solid rgba(34,211,238,0.45); background: rgba(34,211,238,0.15); color: #cffafe; padding: 6px 12px; font-size: 12px; font-weight: 600; }
    button:hover { background: rgba(34,211,238,0.28); }
    pre { margin: 8px 0 0; padding: 10px; border-radius: 8px; border: 1px solid var(--border); background: #020617; overflow-x: auto; max-height: 360px; font-size: 11px; line-height: 1.45; }
    a { color: var(--cyan); text-decoration: none; }
    a:hover { text-decoration: underline; }
  </style>
</head>
<body>
  <header>
    <div class="brand">
      <span>Helm Interactive API Docs</span>
      <span class="pill">v__HELM_VERSION__</span>
    </div>
    <div style="display:flex;align-items:center;gap:10px;flex-wrap:wrap">
      <span id="session-badge" class="pill">Checking session…</span>
      <a href="/api/v1/openapi.json" target="_blank">openapi.json</a>
      <a href="/">Back to Console</a>
    </div>
  </header>
  <main>
    <div class="toolbar">
      <input id="filter" type="search" placeholder="Filter endpoints by path, method, or description…" />
    </div>
    <div id="endpoints">Loading OpenAPI specification…</div>
  </main>
  <script>
    (async function () {
      const badge = document.getElementById('session-badge');
      const container = document.getElementById('endpoints');
      const filterInput = document.getElementById('filter');

      try {
        const stResp = await fetch('/api/v1/auth/status', { credentials: 'same-origin' });
        if (stResp.ok) {
          const st = await stResp.json();
          if (!st.authEnabled) {
            badge.textContent = 'Open mode (no auth wall)';
          } else if (st.user) {
            const method = st.authMethod === 'sso' ? ('SSO · ' + (st.authProviderName || st.authProvider || 'provider')) : 'Session Cookie';
            badge.textContent = st.user.username + ' (' + st.user.role + ') · ' + method;
          } else if (st.authenticated) {
            badge.textContent = 'Authenticated (' + (st.authMethod || 'api_key') + ')';
          } else {
            badge.textContent = 'Not signed in';
          }
        }
      } catch (e) {
        badge.textContent = 'Session check failed';
      }

      const specResp = await fetch('/api/v1/openapi.json', { credentials: 'same-origin' });
      if (!specResp.ok) {
        container.textContent = 'Failed to load /api/v1/openapi.json (HTTP ' + specResp.status + ')';
        return;
      }
      const spec = await specResp.json();
      const entries = [];
      for (const [path, methods] of Object.entries(spec.paths || {})) {
        for (const [method, op] of Object.entries(methods)) {
          entries.push({
            method: method.toUpperCase(),
            path,
            tag: (op.tags && op.tags[0]) || 'General',
            summary: op.summary || '',
            params: op.parameters || [],
            exampleBody: op.requestBody && op.requestBody.content && op.requestBody.content['application/json'] && op.requestBody.content['application/json'].example
          });
        }
      }

      function render(query) {
        const q = (query || '').trim().toLowerCase();
        const filtered = entries.filter(e =>
          !q || e.path.toLowerCase().includes(q) || e.method.toLowerCase().includes(q) || e.summary.toLowerCase().includes(q) || e.tag.toLowerCase().includes(q)
        );
        const byTag = new Map();
        for (const e of filtered) {
          if (!byTag.has(e.tag)) byTag.set(e.tag, []);
          byTag.get(e.tag).push(e);
        }
        container.innerHTML = '';
        for (const [tag, list] of byTag.entries()) {
          const sec = document.createElement('section');
          sec.className = 'tag-group';
          const h = document.createElement('h2');
          h.className = 'tag-title';
          h.textContent = tag;
          sec.appendChild(h);

          for (const item of list) {
            const card = document.createElement('div');
            card.className = 'card';

            const head = document.createElement('div');
            head.className = 'card-head';
            head.innerHTML =
              '<span class="method ' + item.method + '">' + item.method + '</span>' +
              '<span class="path">/api/v1' + item.path + '</span>' +
              '<span class="summary"></span>';
            head.querySelector('.summary').textContent = item.summary;
            head.onclick = () => card.classList.toggle('open');
            card.appendChild(head);

            const body = document.createElement('div');
            body.className = 'card-body';

            const paramInputs = {};
            if (item.params.length > 0) {
              const row = document.createElement('div');
              row.className = 'row';
              for (const p of item.params) {
                const inp = document.createElement('input');
                inp.placeholder = p.in + ':' + p.name + (p.required ? '*' : '');
                if (p.schema && p.schema.default !== undefined) inp.value = String(p.schema.default);
                else if (p.schema && p.schema.example !== undefined) inp.value = String(p.schema.example);
                paramInputs[p.in + ':' + p.name] = { param: p, input: inp };
                row.appendChild(inp);
              }
              body.appendChild(row);
            }

            let bodyArea = null;
            if (!['GET', 'HEAD', 'DELETE'].includes(item.method)) {
              bodyArea = document.createElement('textarea');
              bodyArea.rows = 4;
              bodyArea.style.width = '100%';
              bodyArea.style.marginBottom = '10px';
              bodyArea.value = item.exampleBody ? JSON.stringify(item.exampleBody, null, 2) : '{}';
              body.appendChild(bodyArea);
            }

            const btn = document.createElement('button');
            btn.type = 'button';
            btn.textContent = 'Try It (uses active session)';
            const out = document.createElement('pre');
            out.style.display = 'none';

            btn.onclick = async () => {
              let resolvedPath = '/api/v1' + item.path;
              const qs = new URLSearchParams();
              for (const { param, input } of Object.values(paramInputs)) {
                const val = input.value.trim();
                if (param.in === 'path') {
                  resolvedPath = resolvedPath.replace('{' + param.name + '}', encodeURIComponent(val));
                } else if (param.in === 'query' && val) {
                  qs.set(param.name, val);
                }
              }
              const url = qs.toString() ? resolvedPath + '?' + qs.toString() : resolvedPath;
              const opts = { method: item.method, credentials: 'same-origin', headers: {} };
              if (bodyArea && bodyArea.value.trim()) {
                opts.headers['Content-Type'] = 'application/json';
                opts.body = bodyArea.value;
              }
              out.style.display = 'block';
              out.textContent = 'Sending ' + item.method + ' ' + url + ' …';
              try {
                const res = await fetch(url, opts);
                const text = await res.text();
                let pretty = text;
                try { pretty = JSON.stringify(JSON.parse(text), null, 2); } catch {}
                out.textContent = 'HTTP ' + res.status + ' ' + res.statusText + '\n\n' + pretty;
              } catch (err) {
                out.textContent = 'Request failed: ' + err;
              }
            };

            body.appendChild(btn);
            body.appendChild(out);
            card.appendChild(body);
            sec.appendChild(card);
          }
          container.appendChild(sec);
        }
      }

      filterInput.addEventListener('input', () => render(filterInput.value));
      render('');
    })();
  </script>
</body>
</html>
"#;
