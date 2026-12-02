//! Axum REST API handlers (`/health`, `/api/v1/*`) matching Spec 04 and `web/src/api/client.ts`.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use lokiro_core::{
    AgentInfo, AgentProvider, AgentTransport, AntigravityProjectDescriptor, ApprovalPolicy,
    ApprovalRequest, ApprovalStatus, AuditEvent, CompileOptions, CompiledPlan, CompilerDiagnostic,
    ConnectorProfile, ContextPatchProposal, DashboardQueryOptions, DashboardSnapshot,
    DiagnosticSeverity, DiscoveryPolicy, DiscussionChannel, DiscussionMessage, EdgeKind, FileLease,
    IsolationMode, LlmUsageRecord, LokiroError, MAX_CHILDREN_PER_PARENT, MasterContextDoc,
    MasterContextRevision, PatchStatus, ReasoningEffort, RunStatus, RunStep, SenderType,
    TaskAuthorType, TaskEdge, TaskNode, TaskStatus, WorkflowRun, Workspace,
    WorkspaceAntigravityBinding, WorkspaceProjectBindingStatus, build_dashboard_snapshot,
    compile_workflow_with_docs,
};
use lokiro_runtime::{
    ANTIGRAVITY_SUPPORTED_EFFORTS, AntigravityConnector, AntigravityModelPreset,
    DEFAULT_ANTIGRAVITY_EFFORT, DEFAULT_ANTIGRAVITY_MODEL, DEFAULT_CODEX_API_MODEL,
    DEFAULT_GEMINI_MODEL, antigravity_model_presets, antigravity_preset_model_ids,
    antigravity_tier_for_effort, detect_local_runtimes,
};
use lokiro_store::{
    ConnectorProfilePatch, RunDispatchMode, RunRuntimeState, TaskUpdatePatch, WorkspaceUpdatePatch,
    WorktreeMergeConflictRecord,
};

use crate::orchestrator;
use crate::state::{AppState, OrchestratorCommand, OrchestratorModelOverride};
use crate::workspace_path::{
    default_workspace_name_from_path, evaluate_workspace_antigravity_binding,
    find_workspace_by_path_key, host_antigravity_project_id, normalize_antigravity_project_path,
    resolve_host_workspace_root, resolve_local_workspace_root_path,
    resolve_or_create_workspace_in_store, workspace_path_key,
};

pub mod fs;
use fs::*;

/// Registers all `/health` and `/api/v1/*` routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/health", get(health))
        // Local Filesystem Directory Browser & Native Folder Picker
        .route("/api/v1/fs/directories", get(list_directories))
        .route("/api/v1/fs/pick-directory", post(pick_directory))
        // Workspaces & Antigravity Project Bindings
        .route("/api/v1/workspaces", get(list_workspaces).post(create_workspace))
        .route("/api/v1/workspaces/resolve", post(resolve_workspace))
        .route("/api/v1/workspaces/sessions", get(list_workspace_sessions))
        .route(
            "/api/v1/workspaces/{id}",
            get(get_workspace).patch(update_workspace),
        )
        .route(
            "/api/v1/workspaces/{id}/antigravity-project/resolve",
            post(resolve_workspace_antigravity_project),
        )
        .route(
            "/api/v1/antigravity/projects",
            get(list_antigravity_projects),
        )
        // Master Context
        .route("/api/v1/workspaces/{id}/context", get(get_workspace_context))
        .route("/api/v1/workspaces/{id}/context/docs", post(create_context_doc))
        .route(
            "/api/v1/context/docs/{doc_id}",
            get(get_context_doc).put(update_context_doc),
        )
        .route(
            "/api/v1/context/docs/{doc_id}/revisions",
            get(list_context_revisions),
        )
        .route(
            "/api/v1/workspaces/{id}/context/proposals",
            get(list_context_proposals).post(propose_context_patch),
        )
        .route(
            "/api/v1/context/proposals/{proposal_id}/resolve",
            post(resolve_context_proposal),
        )
        // Tasks & DAG Edges
        .route(
            "/api/v1/workspaces/{id}/tasks",
            get(list_tasks).post(create_task),
        )
        .route(
            "/api/v1/workspaces/{id}/tasks/generate-title",
            post(generate_task_title),
        )
        .route("/api/v1/tasks/by-path", post(create_task_by_path))
        .route(
            "/api/v1/tasks/{task_id}",
            get(get_task).patch(update_task).delete(delete_task),
        )
        .route("/api/v1/tasks/{task_id}/session", get(get_task_session))
        .route(
            "/api/v1/tasks/{task_id}/session/message",
            post(post_task_session_message),
        )
        .route(
            "/api/v1/tasks/{parent_task_id}/subtasks",
            post(create_subtask),
        )
        .route(
            "/api/v1/tasks/{task_id}/decompose",
            post(decompose_task),
        )
        .route(
            "/api/v1/workspaces/{id}/tasks/decompose-batch",
            post(decompose_tasks_batch),
        )
        .route(
            "/api/v1/workspaces/{id}/edges",
            get(list_edges).post(create_edge),
        )
        .route("/api/v1/edges/{edge_id}", delete(delete_edge))
        // Compiler & Workflow Runs
        .route("/api/v1/workspaces/{id}/compile", post(compile_workspace))
        .route(
            "/api/v1/workspaces/{id}/runs",
            get(list_runs).post(start_run),
        )
        .route("/api/v1/runs/{run_id}", get(get_run_detail))
        .route("/api/v1/runs/{run_id}/pause", post(pause_run))
        .route("/api/v1/runs/{run_id}/resume", post(resume_run))
        .route("/api/v1/runs/{run_id}/cancel", post(cancel_run))
        .route("/api/v1/runs/{run_id}/dispatch-mock", post(dispatch_mock_run))
        .route("/api/v1/runs/{run_id}/dispatch-live", post(dispatch_live_run))
        .route("/api/v1/runs/{run_id}/recover", post(recover_run))
        .route("/api/v1/runs/{run_id}/timeline", get(get_run_timeline))
        .route("/api/v1/runs/{run_id}/channels", get(get_run_channels))
        // Worktree Merge Conflicts
        .route(
            "/api/v1/workspaces/{id}/worktree-conflicts",
            get(list_worktree_conflicts),
        )
        .route(
            "/api/v1/worktree-conflicts/{conflict_id}/retry",
            post(retry_worktree_conflict),
        )
        // Bounded Discussions
        .route("/api/v1/workspaces/{id}/channels", get(list_workspace_channels))
        .route(
            "/api/v1/channels/{channel_id}/messages",
            get(list_channel_messages).post(post_channel_message),
        )
        // Approvals
        .route("/api/v1/workspaces/{id}/approvals", get(list_workspace_approvals))
        .route(
            "/api/v1/workspaces/{id}/approvals/summarize-pending",
            post(summarize_pending_approvals),
        )
        .route("/api/v1/approvals", get(list_all_approvals))
        .route(
            "/api/v1/approvals/{approval_id}/resolve",
            post(resolve_approval),
        )
        .route(
            "/api/v1/approvals/{approval_id}/summarize",
            post(summarize_approval),
        )
        .route(
            "/api/v1/approvals/{approval_id}/summary",
            post(submit_approval_summary),
        )
        // Agents & Leases
        .route("/api/v1/workspaces/{id}/agents", get(list_workspace_agents))
        .route("/api/v1/agents", get(list_all_agents))
        .route("/api/v1/workspaces/{id}/leases", get(list_workspace_leases))
        .route("/api/v1/leases", get(list_all_leases))
        .route("/api/v1/leases/{lease_id}", delete(release_lease))
        // Connectors
        .route(
            "/api/v1/workspaces/{id}/connectors/status",
            get(get_workspace_connectors_status),
        )
        .route(
            "/api/v1/workspaces/{id}/connectors/init",
            post(init_workspace_connectors),
        )
        .route(
            "/api/v1/workspaces/{id}/connectors/profiles",
            get(list_workspace_connector_profiles).post(create_workspace_connector_profile),
        )
        .route(
            "/api/v1/connectors/profiles/{profile_id}",
            axum::routing::patch(update_connector_profile).delete(delete_connector_profile),
        )
        .route("/api/v1/connectors/status", get(get_global_connectors_status))
        .route("/api/v1/connectors/generate", post(generate_connectors))
        // Audit Replay
        .route("/api/v1/workspaces/{id}/audit", get(list_workspace_audit))
        // Telemetry & Dashboard
        .route("/api/v1/workspaces/{id}/dashboard", get(get_workspace_dashboard))
        .route(
            "/api/v1/workspaces/{id}/telemetry/usage",
            get(list_workspace_telemetry_usage).post(record_workspace_telemetry_usage),
        )
}

// =============================================================================
// Error Handling
// =============================================================================

#[derive(Debug)]
pub struct ApiError(pub LokiroError);

impl From<LokiroError> for ApiError {
    fn from(err: LokiroError) -> Self {
        Self(err)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code) = match &self.0 {
            LokiroError::NotFound(_) => (StatusCode::NOT_FOUND, "NOT_FOUND"),
            LokiroError::Conflict(_) => (StatusCode::CONFLICT, "CONFLICT"),
            LokiroError::Validation(_) => (StatusCode::BAD_REQUEST, "VALIDATION_ERROR"),
            LokiroError::CycleDetected(_) => (StatusCode::UNPROCESSABLE_ENTITY, "CYCLE_DETECTED"),
            LokiroError::LeaseDenied(_) => (StatusCode::LOCKED, "LEASE_DENIED"),
            LokiroError::PolicyViolation(_) => (StatusCode::FORBIDDEN, "POLICY_VIOLATION"),
            LokiroError::ApprovalRequired(_) => (StatusCode::CONFLICT, "APPROVAL_REQUIRED"),
            LokiroError::Storage(_) => (StatusCode::INTERNAL_SERVER_ERROR, "STORAGE_ERROR"),
            LokiroError::Runtime(_) => (StatusCode::INTERNAL_SERVER_ERROR, "RUNTIME_ERROR"),
            LokiroError::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR"),
        };

        let body = json!({
            "error": self.0.to_string(),
            "code": code,
        });
        (status, Json(body)).into_response()
    }
}

type ApiResult<T> = Result<T, ApiError>;

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

const fn default_true() -> bool {
    true
}

// =============================================================================
// Health
// =============================================================================

#[derive(Debug, Serialize)]
struct HealthResponse {
    status: &'static str,
    sqlite_wal: bool,
    version: &'static str,
}

async fn health(State(state): State<AppState>) -> ApiResult<Json<HealthResponse>> {
    // Verify SQLite connectivity by executing a lightweight read query.
    let _ = state.store.list_workspaces().await?;
    Ok(Json(HealthResponse {
        status: "ok",
        sqlite_wal: !state.store.pool().is_closed(),
        version: env!("CARGO_PKG_VERSION"),
    }))
}

// =============================================================================
// Workspaces & Workspace-Grouped Multi-Task Sessions
// =============================================================================

#[derive(Debug, Deserialize)]
struct CreateWorkspaceRequest {
    name: String,
    root_path: String,
    description: Option<String>,
    default_isolation: Option<IsolationMode>,
    antigravity_project_id: Option<String>,
    #[serde(default)]
    resolve_existing: bool,
}

#[derive(Debug, Deserialize)]
struct UpdateWorkspaceRequest {
    name: Option<String>,
    root_path: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    description: Option<Option<String>>,
    default_isolation: Option<IsolationMode>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    antigravity_project_id: Option<Option<String>>,
}

#[derive(Debug, Deserialize)]
struct ResolveWorkspaceRequest {
    root_path: String,
    name: Option<String>,
    description: Option<String>,
    default_isolation: Option<IsolationMode>,
    antigravity_project_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AntigravityProjectsResponse {
    available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    host_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    host_workspace_root: Option<String>,
    projects: Vec<AntigravityProjectDescriptor>,
    workspace_bindings: Vec<WorkspaceAntigravityBinding>,
}

#[derive(Debug, Default, Deserialize)]
struct ResolveWorkspaceProjectRequest {
    #[serde(default, deserialize_with = "deserialize_double_option")]
    antigravity_project_id: Option<Option<String>>,
    create_if_missing: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ResolveWorkspaceProjectResponse {
    workspace: Workspace,
    binding: WorkspaceAntigravityBinding,
    resolved: bool,
    created_project: bool,
    source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ResolveWorkspaceResponse {
    workspace: Workspace,
    created: bool,
    normalized_root_path: String,
}

#[derive(Debug, Deserialize)]
struct WorkspaceSessionsQuery {
    include_done: Option<bool>,
    limit_per_workspace: Option<usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct WorkspaceTaskCounts {
    total: usize,
    active: usize,
    in_review: usize,
    done: usize,
    blocked: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TaskSessionSummary {
    task: TaskNode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    conversation_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    phase: Option<String>,
    #[serde(default)]
    active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    provider: Option<AgentProvider>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transport: Option<AgentTransport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default)]
    shared_conversation: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shared_parent_task_id: Option<String>,
    #[serde(default)]
    child_count: usize,
    #[serde(default)]
    pending_approvals: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    latest_summary: Option<String>,
    last_activity_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WorkspaceSessionGroup {
    workspace: Workspace,
    normalized_root_path: String,
    task_counts: WorkspaceTaskCounts,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    active_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    antigravity_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    host_antigravity_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    host_workspace_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project_binding_status: Option<WorkspaceProjectBindingStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project_binding_warning: Option<String>,
    tasks: Vec<TaskSessionSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WorkspaceSessionsResponse {
    workspaces: Vec<WorkspaceSessionGroup>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TaskSharedSessionInfo {
    scope_key: String,
    parent_task_id: String,
    conversation_id: String,
    provider: AgentProvider,
    transport: AgentTransport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TaskSessionDetailResponse {
    workspace: Workspace,
    task: TaskNode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent_task: Option<TaskNode>,
    child_tasks: Vec<TaskNode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    active_conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shared_session: Option<TaskSharedSessionInfo>,
    channels: Vec<DiscussionChannel>,
    messages: Vec<DiscussionMessage>,
    events: Vec<AuditEvent>,
    pending_approvals: Vec<ApprovalRequest>,
}

#[derive(Debug, Deserialize)]
struct PostTaskSessionMessageRequest {
    content: String,
    sender_name: Option<String>,
    channel_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PostTaskSessionMessageResponse {
    channel: DiscussionChannel,
    message: DiscussionMessage,
}

#[derive(Debug, Deserialize)]
struct CreateTaskByPathRequest {
    working_path: String,
    workspace_name: Option<String>,
    workspace_description: Option<String>,
    default_isolation: Option<IsolationMode>,
    antigravity_project_id: Option<String>,
    #[serde(flatten)]
    task: CreateTaskRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CreateTaskByPathResponse {
    workspace: Workspace,
    workspace_created: bool,
    normalized_root_path: String,
    task: TaskNode,
}

#[derive(Debug, Clone)]
struct AntigravitySessionInfo {
    ls_base_url: Option<String>,
    csrf_token: Option<String>,
    host_project_id: Option<String>,
    host_workspace_root: Option<String>,
}

fn local_ls_http_client() -> reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .no_proxy()
                .timeout(std::time::Duration::from_secs(5))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new())
        })
        .clone()
}

fn normalize_ls_base_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        Some(trimmed.trim_end_matches('/').to_string())
    } else {
        Some(format!("http://{}", trimmed.trim_end_matches('/')))
    }
}

async fn resolve_antigravity_session_info(state: &AppState) -> AntigravitySessionInfo {
    if let Some(ov) = state.antigravity_session_override.read().await.clone() {
        return AntigravitySessionInfo {
            ls_base_url: ov.ls_base_url.as_deref().and_then(normalize_ls_base_url),
            csrf_token: ov
                .csrf_token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            host_project_id: ov
                .host_project_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            host_workspace_root: ov
                .host_workspace_root
                .as_deref()
                .map(resolve_local_workspace_root_path)
                .filter(|s| !s.is_empty()),
        };
    }

    let ls_base_url = std::env::var("ANTIGRAVITY_LS_ADDRESS")
        .ok()
        .as_deref()
        .and_then(normalize_ls_base_url);
    let csrf_token = std::env::var("ANTIGRAVITY_CSRF_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let host_project_id = host_antigravity_project_id();
    let host_workspace_root = resolve_host_workspace_root();

    AntigravitySessionInfo {
        ls_base_url,
        csrf_token,
        host_project_id,
        host_workspace_root,
    }
}

fn is_connect_unimplemented_status(status: reqwest::StatusCode, body: &str) -> bool {
    if matches!(
        status,
        reqwest::StatusCode::NOT_FOUND
            | reqwest::StatusCode::NOT_IMPLEMENTED
            | reqwest::StatusCode::METHOD_NOT_ALLOWED
    ) {
        return true;
    }
    let lower = body.to_ascii_lowercase();
    lower.contains("\"code\":\"unimplemented\"")
        || lower.contains("\"code\": \"unimplemented\"")
        || lower.contains("unimplemented")
        || lower.contains("unknown service")
        || lower.contains("unknown method")
}

async fn call_antigravity_ls_connect(
    base_url: &str,
    csrf_token: &str,
    service: &str,
    method: &str,
    body: &Value,
) -> Result<Value, (Option<reqwest::StatusCode>, String)> {
    let url = format!("{base_url}/{service}/{method}");
    let resp = local_ls_http_client()
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Connect-Protocol-Version", "1")
        .header("x-antigravity-csrf-token", csrf_token)
        .json(body)
        .send()
        .await
        .map_err(|err| (None, err.to_string()))?;

    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err((Some(status), text));
    }
    serde_json::from_str::<Value>(&text).map_err(|err| (Some(status), err.to_string()))
}

fn collect_ls_paths(val: &Value, out: &mut Vec<String>) {
    match val {
        Value::String(s) => {
            let norm = normalize_antigravity_project_path(s);
            if !norm.is_empty() {
                let key = workspace_path_key(&norm);
                if !out.iter().any(|existing| workspace_path_key(existing) == key) {
                    out.push(norm);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_ls_paths(item, out);
            }
        }
        Value::Object(map) => {
            for key in [
                "workspacePaths",
                "workspace_paths",
                "workspaceUris",
                "workspace_uris",
                "workspacePath",
                "workspace_path",
                "workspaceUri",
                "workspace_uri",
                "rootPath",
                "root_path",
                "rootUri",
                "root_uri",
                "path",
                "uri",
                "directory",
                "dir",
                "cwd",
                "folders",
                "roots",
                "paths",
                "directories",
            ] {
                if let Some(child) = map.get(key) {
                    collect_ls_paths(child, out);
                }
            }
        }
        _ => {}
    }
}

fn parse_ls_project_descriptor(val: &Value) -> Option<AntigravityProjectDescriptor> {
    let map = val.as_object()?;
    let id = map
        .get("id")
        .or_else(|| map.get("projectId"))
        .or_else(|| map.get("project_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let mut workspace_paths = Vec::new();
    collect_ls_paths(val, &mut workspace_paths);
    if let Some(nested) = map.get("workspace").or_else(|| map.get("metadata")) {
        collect_ls_paths(nested, &mut workspace_paths);
    }
    let name = map
        .get("name")
        .or_else(|| map.get("displayName"))
        .or_else(|| map.get("display_name"))
        .or_else(|| map.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            workspace_paths
                .first()
                .map(|p| default_workspace_name_from_path(p))
        })
        .unwrap_or_else(|| id.clone());
    Some(AntigravityProjectDescriptor {
        id,
        name,
        workspace_paths,
    })
}

fn parse_ls_projects_response(payload: &Value) -> Vec<AntigravityProjectDescriptor> {
    let arr = payload
        .as_array()
        .or_else(|| payload.get("projects").and_then(Value::as_array))
        .or_else(|| payload.get("items").and_then(Value::as_array))
        .or_else(|| payload.get("workspaces").and_then(Value::as_array))
        .or_else(|| payload.get("data").and_then(Value::as_array));
    let Some(items) = arr else {
        return Vec::new();
    };
    let mut by_id: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<AntigravityProjectDescriptor> = Vec::new();
    for item in items {
        let Some(desc) = parse_ls_project_descriptor(item) else {
            continue;
        };
        if let Some(&idx) = by_id.get(&desc.id) {
            for p in desc.workspace_paths {
                let k = workspace_path_key(&p);
                if !out[idx]
                    .workspace_paths
                    .iter()
                    .any(|e| workspace_path_key(e) == k)
                {
                    out[idx].workspace_paths.push(p);
                }
            }
        } else {
            by_id.insert(desc.id.clone(), out.len());
            out.push(desc);
        }
    }
    out
}

fn parse_ls_projects_from_conversations(payload: &Value) -> Vec<AntigravityProjectDescriptor> {
    let arr = payload
        .as_array()
        .or_else(|| payload.get("conversations").and_then(Value::as_array))
        .or_else(|| payload.get("items").and_then(Value::as_array))
        .or_else(|| payload.get("data").and_then(Value::as_array));
    let Some(items) = arr else {
        return Vec::new();
    };
    let mut by_id: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<AntigravityProjectDescriptor> = Vec::new();
    for item in items {
        let conv = item.get("conversation").unwrap_or(item);
        let Some(map) = conv.as_object() else {
            continue;
        };
        let proj = map.get("project");
        let id = proj
            .and_then(|p| {
                p.get("id")
                    .or_else(|| p.get("projectId"))
                    .or_else(|| p.get("project_id"))
            })
            .or_else(|| map.get("projectId"))
            .or_else(|| map.get("project_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let Some(id) = id else {
            continue;
        };
        let mut workspace_paths = Vec::new();
        if let Some(p) = proj {
            collect_ls_paths(p, &mut workspace_paths);
        }
        collect_ls_paths(conv, &mut workspace_paths);
        if let Some(meta) = map.get("metadata") {
            collect_ls_paths(meta, &mut workspace_paths);
        }
        let name = proj
            .and_then(|p| {
                p.get("name")
                    .or_else(|| p.get("displayName"))
                    .or_else(|| p.get("display_name"))
            })
            .or_else(|| map.get("projectName").or_else(|| map.get("project_name")))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                workspace_paths
                    .first()
                    .map(|p| default_workspace_name_from_path(p))
            })
            .unwrap_or_else(|| id.clone());
        if let Some(&idx) = by_id.get(&id) {
            for p in workspace_paths {
                let k = workspace_path_key(&p);
                if !out[idx]
                    .workspace_paths
                    .iter()
                    .any(|e| workspace_path_key(e) == k)
                {
                    out[idx].workspace_paths.push(p);
                }
            }
        } else {
            by_id.insert(id.clone(), out.len());
            out.push(AntigravityProjectDescriptor {
                id,
                name,
                workspace_paths,
            });
        }
    }
    out
}

async fn discover_antigravity_projects_from_ls(
    session: &AntigravitySessionInfo,
) -> (bool, Vec<AntigravityProjectDescriptor>) {
    let (Some(base_url), Some(csrf)) = (
        session.ls_base_url.as_deref(),
        session.csrf_token.as_deref(),
    ) else {
        return (false, Vec::new());
    };

    match call_antigravity_ls_connect(
        base_url,
        csrf,
        "product.v1.ProjectService",
        "ListProjects",
        &json!({}),
    )
    .await
    {
        Ok(val) => return (true, parse_ls_projects_response(&val)),
        Err((Some(st), body)) if is_connect_unimplemented_status(st, &body) => {}
        Err((None, _)) => return (false, Vec::new()),
        Err(_) => return (true, Vec::new()),
    }

    match call_antigravity_ls_connect(
        base_url,
        csrf,
        "product.v1.ConversationService",
        "ListProjects",
        &json!({}),
    )
    .await
    {
        Ok(val) => return (true, parse_ls_projects_response(&val)),
        Err((Some(st), body)) if is_connect_unimplemented_status(st, &body) => {}
        Err((None, _)) => return (false, Vec::new()),
        Err(_) => return (true, Vec::new()),
    }

    match call_antigravity_ls_connect(
        base_url,
        csrf,
        "product.v1.ConversationService",
        "ListConversations",
        &json!({}),
    )
    .await
    {
        Ok(val) => (true, parse_ls_projects_from_conversations(&val)),
        Err((Some(st), body)) if is_connect_unimplemented_status(st, &body) => (true, Vec::new()),
        Err((None, _)) => (false, Vec::new()),
        Err(_) => (true, Vec::new()),
    }
}

async fn create_antigravity_project_in_ls(
    session: &AntigravitySessionInfo,
    name: &str,
    normalized_root: &str,
) -> Option<AntigravityProjectDescriptor> {
    let (Some(base_url), Some(csrf)) = (
        session.ls_base_url.as_deref(),
        session.csrf_token.as_deref(),
    ) else {
        return None;
    };
    let clean_name = name.trim();
    let effective_name = if clean_name.is_empty() {
        default_workspace_name_from_path(normalized_root)
    } else {
        clean_name.to_string()
    };
    let body = json!({
        "name": effective_name,
        "displayName": effective_name,
        "rootPath": normalized_root,
        "workspacePaths": [normalized_root],
    });
    match call_antigravity_ls_connect(
        base_url,
        csrf,
        "product.v1.ProjectService",
        "CreateProject",
        &body,
    )
    .await
    {
        Ok(val) => {
            let candidate = val.get("project").unwrap_or(&val);
            let mut desc = parse_ls_project_descriptor(candidate)?;
            if desc.workspace_paths.is_empty() {
                desc.workspace_paths.push(normalized_root.to_string());
            }
            Some(desc)
        }
        Err(_) => None,
    }
}

async fn list_workspaces(State(state): State<AppState>) -> ApiResult<Json<Vec<Workspace>>> {
    Ok(Json(state.store.list_workspaces().await?))
}

async fn create_workspace(
    State(state): State<AppState>,
    Json(req): Json<CreateWorkspaceRequest>,
) -> ApiResult<(StatusCode, Json<Workspace>)> {
    if req.name.trim().is_empty() {
        return Err(LokiroError::Validation("workspace name must not be empty".into()).into());
    }
    if req.root_path.trim().is_empty() {
        return Err(LokiroError::Validation("workspace root_path must not be empty".into()).into());
    }
    let normalized = resolve_local_workspace_root_path(&req.root_path);
    let target_key = workspace_path_key(&normalized);
    let clean_pid = req
        .antigravity_project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    if let Some(existing) = find_workspace_by_path_key(&state.store, &target_key).await? {
        if req.resolve_existing {
            if existing.antigravity_project_id.is_none()
                && let Some(ref pid) = clean_pid
                && let Ok(updated) = state
                    .store
                    .set_workspace_antigravity_project_id(&existing.id, Some(pid))
                    .await
            {
                return Ok((StatusCode::OK, Json(updated)));
            }
            return Ok((StatusCode::OK, Json(existing)));
        }
        return Err(LokiroError::Conflict(format!(
            "workspace already exists for root_path '{normalized}' (existing id '{}')",
            existing.id
        ))
        .into());
    }
    let now = Utc::now();
    let ws = Workspace {
        id: Uuid::new_v4().to_string(),
        name: req.name.trim().to_string(),
        root_path: normalized,
        description: req.description,
        default_isolation: req.default_isolation.unwrap_or(IsolationMode::GitWorktree),
        antigravity_project_id: clean_pid,
        created_at: now,
        updated_at: now,
    };
    let created = state.store.create_workspace(ws).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn resolve_workspace(
    State(state): State<AppState>,
    Json(req): Json<ResolveWorkspaceRequest>,
) -> ApiResult<(StatusCode, Json<ResolveWorkspaceResponse>)> {
    if req.root_path.trim().is_empty() {
        return Err(LokiroError::Validation("workspace root_path must not be empty".into()).into());
    }
    let (workspace, created, normalized_root_path) = resolve_or_create_workspace_in_store(
        &state.store,
        &req.root_path,
        req.name.as_deref(),
        req.description.as_deref(),
        req.default_isolation,
        req.antigravity_project_id.as_deref(),
    )
    .await?;
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((
        status,
        Json(ResolveWorkspaceResponse {
            workspace,
            created,
            normalized_root_path,
        }),
    ))
}

async fn get_workspace(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Workspace>> {
    Ok(Json(state.store.get_workspace(&id).await?))
}

async fn update_workspace(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<UpdateWorkspaceRequest>,
) -> ApiResult<Json<Workspace>> {
    let resolved_root = req
        .root_path
        .as_deref()
        .map(resolve_local_workspace_root_path);
    let updated = state
        .store
        .update_workspace(
            &id,
            WorkspaceUpdatePatch {
                name: req.name,
                root_path: resolved_root,
                description: req.description,
                default_isolation: req.default_isolation,
                antigravity_project_id: req.antigravity_project_id,
            },
        )
        .await?;
    Ok(Json(updated))
}

async fn list_antigravity_projects(
    State(state): State<AppState>,
) -> ApiResult<Json<AntigravityProjectsResponse>> {
    let session = resolve_antigravity_session_info(&state).await;
    let (available, projects) = discover_antigravity_projects_from_ls(&session).await;
    let workspaces = state.store.list_workspaces().await?;
    let workspace_bindings = workspaces
        .iter()
        .map(|ws| {
            evaluate_workspace_antigravity_binding(
                ws,
                &projects,
                session.host_project_id.as_deref(),
                session.host_workspace_root.as_deref(),
            )
        })
        .collect();

    Ok(Json(AntigravityProjectsResponse {
        available,
        host_project_id: session.host_project_id,
        host_workspace_root: session.host_workspace_root,
        projects,
        workspace_bindings,
    }))
}

async fn resolve_workspace_antigravity_project(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    body: Option<Json<ResolveWorkspaceProjectRequest>>,
) -> ApiResult<Json<ResolveWorkspaceProjectResponse>> {
    let req = body.map(|Json(v)| v).unwrap_or_default();
    let ws = state.store.get_workspace(&id).await?;
    let session = resolve_antigravity_session_info(&state).await;
    let (ls_available, mut projects) = discover_antigravity_projects_from_ls(&session).await;

    // 1. Explicit bind / clear requested by caller.
    if let Some(explicit_opt) = req.antigravity_project_id {
        let clean = explicit_opt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let updated = state
            .store
            .set_workspace_antigravity_project_id(&id, clean.as_deref())
            .await?;
        let binding = evaluate_workspace_antigravity_binding(
            &updated,
            &projects,
            session.host_project_id.as_deref(),
            session.host_workspace_root.as_deref(),
        );
        let (resolved, source, message) = if let Some(ref pid) = clean {
            (
                true,
                "explicit_binding".to_string(),
                Some(format!(
                    "Bound workspace '{}' to Antigravity project '{pid}'.",
                    updated.name
                )),
            )
        } else {
            (
                false,
                "cleared".to_string(),
                Some(format!(
                    "Cleared Antigravity project binding on workspace '{}'.",
                    updated.name
                )),
            )
        };
        return Ok(Json(ResolveWorkspaceProjectResponse {
            workspace: updated,
            binding,
            resolved,
            created_project: false,
            source,
            message,
        }));
    }

    // 2. Auto-match against discovered Antigravity projects via strict exact canonical path key.
    let normalized_root = resolve_local_workspace_root_path(&ws.root_path);
    let ws_key = workspace_path_key(&normalized_root);
    if let Some(matched) = projects.iter().find(|p| {
        p.workspace_paths.iter().any(|candidate| {
            let ckey = workspace_path_key(&normalize_antigravity_project_path(candidate));
            !ckey.is_empty() && ckey == ws_key
        })
    }) {
        let matched_id = matched.id.clone();
        let matched_name = matched.name.clone();
        let updated = state
            .store
            .set_workspace_antigravity_project_id(&id, Some(&matched_id))
            .await?;
        let binding = evaluate_workspace_antigravity_binding(
            &updated,
            &projects,
            session.host_project_id.as_deref(),
            session.host_workspace_root.as_deref(),
        );
        return Ok(Json(ResolveWorkspaceProjectResponse {
            workspace: updated,
            binding,
            resolved: true,
            created_project: false,
            source: "ls_project_match".to_string(),
            message: Some(format!(
                "Matched and bound Antigravity project '{matched_name}' ({matched_id}) for '{normalized_root}'."
            )),
        }));
    }

    // 3. Optionally create a project in the local Antigravity Language Server.
    if req.create_if_missing.unwrap_or(true)
        && ls_available
        && let Some(created) =
            create_antigravity_project_in_ls(&session, &ws.name, &normalized_root).await
    {
        let created_id = created.id.clone();
        let created_name = created.name.clone();
        projects.push(created);
        let updated = state
            .store
            .set_workspace_antigravity_project_id(&id, Some(&created_id))
            .await?;
        let binding = evaluate_workspace_antigravity_binding(
            &updated,
            &projects,
            session.host_project_id.as_deref(),
            session.host_workspace_root.as_deref(),
        );
        return Ok(Json(ResolveWorkspaceProjectResponse {
            workspace: updated,
            binding,
            resolved: true,
            created_project: true,
            source: "ls_project_created".to_string(),
            message: Some(format!(
                "Created and bound Antigravity project '{created_name}' ({created_id}) for '{normalized_root}'."
            )),
        }));
    }

    // 4. Host session path matches target workspace path -> persist host_project_id.
    let host_matches = session
        .host_workspace_root
        .as_deref()
        .map(workspace_path_key)
        .is_some_and(|hk| !hk.is_empty() && !ws_key.is_empty() && hk == ws_key);
    if host_matches && let Some(ref host_pid) = session.host_project_id {
        let updated = state
            .store
            .set_workspace_antigravity_project_id(&id, Some(host_pid))
            .await?;
        let binding = evaluate_workspace_antigravity_binding(
            &updated,
            &projects,
            session.host_project_id.as_deref(),
            session.host_workspace_root.as_deref(),
        );
        return Ok(Json(ResolveWorkspaceProjectResponse {
            workspace: updated,
            binding,
            resolved: true,
            created_project: false,
            source: "host_env_matched".to_string(),
            message: Some(format!(
                "Workspace '{normalized_root}' matches active host Antigravity project '{host_pid}'."
            )),
        }));
    }

    // 5. Unresolved: never silently bind mismatched host project!
    let binding = evaluate_workspace_antigravity_binding(
        &ws,
        &projects,
        session.host_project_id.as_deref(),
        session.host_workspace_root.as_deref(),
    );
    let msg = if !ls_available {
        format!(
            "No active Antigravity Language Server connection detected (ANTIGRAVITY_LS_ADDRESS/ANTIGRAVITY_CSRF_TOKEN unset) to auto-discover a project for '{normalized_root}'. You can enter `antigravity_project_id` manually."
        )
    } else {
        format!(
            "No Antigravity project matched '{normalized_root}'. Open this folder in Antigravity or bind `antigravity_project_id` manually."
        )
    };
    Ok(Json(ResolveWorkspaceProjectResponse {
        workspace: ws,
        binding,
        resolved: false,
        created_project: false,
        source: "unresolved".to_string(),
        message: Some(msg),
    }))
}

fn read_nonempty_str(val: &Value, key: &str) -> Option<String> {
    val.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn parse_provider_field(val: &Value, key: &str) -> Option<AgentProvider> {
    read_nonempty_str(val, key).and_then(|s| s.parse::<AgentProvider>().ok())
}

fn parse_transport_field(val: &Value, key: &str) -> Option<AgentTransport> {
    read_nonempty_str(val, key).and_then(|s| s.parse::<AgentTransport>().ok())
}

async fn lookup_task_shared_session(
    store: &lokiro_store::Store,
    workspace_id: &str,
    runs: &[WorkflowRun],
    task: &TaskNode,
) -> Option<TaskSharedSessionInfo> {
    let mut scopes = Vec::new();
    for run in runs {
        if run.compiled_plan.included_task_ids.iter().any(|id| id == &task.id) {
            scopes.push(AppState::workspace_session_scope(workspace_id, Some(&run.id)));
            scopes.push(run.id.clone());
        }
    }
    scopes.push(AppState::workspace_session_scope(workspace_id, None));

    let mut parent_keys = Vec::new();
    if let Some(ref pid) = task.parent_task_id {
        parent_keys.push(pid.as_str());
    }
    if let Some(group) = read_nonempty_str(&task.metadata, "shared_context_group")
        && !parent_keys.iter().any(|k| *k == group.as_str())
    {
        // checked below
        for scope in &scopes {
            if let Ok(Some(rec)) = store.get_shared_session(scope, &group).await {
                return Some(TaskSharedSessionInfo {
                    scope_key: rec.scope_key,
                    parent_task_id: rec.parent_task_id,
                    conversation_id: rec.conversation_id,
                    provider: rec.provider,
                    transport: rec.transport,
                    model: rec.model,
                    updated_at: rec.updated_at,
                });
            }
        }
    }
    parent_keys.push(task.id.as_str());

    for scope in &scopes {
        for pkey in &parent_keys {
            if let Ok(Some(rec)) = store.get_shared_session(scope, pkey).await {
                return Some(TaskSharedSessionInfo {
                    scope_key: rec.scope_key,
                    parent_task_id: rec.parent_task_id,
                    conversation_id: rec.conversation_id,
                    provider: rec.provider,
                    transport: rec.transport,
                    model: rec.model,
                    updated_at: rec.updated_at,
                });
            }
        }
    }
    None
}

fn is_task_channel(channel: &DiscussionChannel, task_id: &str) -> bool {
    if channel.participant_task_ids.iter().any(|id| id == task_id) {
        return true;
    }
    if channel.name == format!("task:{task_id}") {
        return true;
    }
    if channel.name.starts_with(&format!("handoff:{task_id}->"))
        || channel.name.ends_with(&format!("->{task_id}"))
    {
        return true;
    }
    false
}

async fn list_workspace_sessions(
    State(state): State<AppState>,
    Query(q): Query<WorkspaceSessionsQuery>,
) -> ApiResult<Json<WorkspaceSessionsResponse>> {
    let include_done = q.include_done.unwrap_or(true);
    let session = resolve_antigravity_session_info(&state).await;
    let workspaces = state.store.list_workspaces().await?;
    let mut groups_with_ts: Vec<(DateTime<Utc>, WorkspaceSessionGroup)> =
        Vec::with_capacity(workspaces.len());

    for ws in workspaces {
        let binding = evaluate_workspace_antigravity_binding(
            &ws,
            &[],
            session.host_project_id.as_deref(),
            session.host_workspace_root.as_deref(),
        );
        let normalized_root_path = binding.normalized_root_path.clone();
        let tasks = state.store.list_tasks(&ws.id, None).await?;
        let runs = state.store.list_runs(&ws.id).await?;
        let pending_approvals = state
            .store
            .list_approvals(&ws.id, Some(ApprovalStatus::Pending))
            .await?;
        let recent_events = state
            .store
            .list_latest_timeline(&ws.id, None, None, None, Some(400))
            .await?;
        let active_jobs = state
            .store
            .list_active_runtime_jobs(Some(&ws.id))
            .await
            .unwrap_or_default();
        let worktree_conflicts = state
            .store
            .list_worktree_merge_conflicts(&ws.id, None)
            .await
            .unwrap_or_default();

        let active_run_id = runs
            .iter()
            .filter(|r| matches!(r.status, RunStatus::Running | RunStatus::WaitingApproval))
            .max_by_key(|r| r.created_at)
            .or_else(|| runs.iter().max_by_key(|r| r.created_at))
            .map(|r| r.id.clone());

        let mut child_counts: HashMap<String, usize> = HashMap::new();
        let mut parent_by_task: HashMap<String, String> = HashMap::new();
        for t in &tasks {
            if let Some(ref pid) = t.parent_task_id {
                parent_by_task.insert(t.id.clone(), pid.clone());
                if t.status != TaskStatus::Cancelled {
                    *child_counts.entry(pid.clone()).or_insert(0) += 1;
                }
            }
        }

        let mut approvals_by_task: HashMap<&str, usize> = HashMap::new();
        for appr in &pending_approvals {
            if let Some(ref tid) = appr.task_id {
                *approvals_by_task.entry(tid.as_str()).or_insert(0) += 1;
            }
        }

        let mut events_by_task: HashMap<String, Vec<&AuditEvent>> = HashMap::new();
        for ev in &recent_events {
            if let Some(ref tid) = ev.task_id {
                events_by_task.entry(tid.clone()).or_default().push(ev);
            }
            if matches!(
                ev.event_type.as_str(),
                "worktree.merge_started"
                    | "worktree.merged"
                    | "worktree.merge_conflict"
                    | "worktree.conflict_party_responded"
                    | "worktree.merge_conflict_resolved"
                    | "worktree.merge_conflict_escalated"
                    | "worktree.merge_failed"
            ) {
                let parent_tid = read_nonempty_str(&ev.payload, "parent_task_id").or_else(|| {
                    ev.task_id
                        .as_deref()
                        .and_then(|tid| parent_by_task.get(tid).cloned())
                });
                if let Some(pid) = parent_tid
                    && ev.task_id.as_deref() != Some(pid.as_str())
                {
                    events_by_task.entry(pid).or_default().push(ev);
                }
            }
        }

        let mut conflicts_by_task: HashMap<String, Vec<&lokiro_store::WorktreeMergeConflictRecord>> =
            HashMap::new();
        for conflict in &worktree_conflicts {
            conflicts_by_task
                .entry(conflict.incoming_task_id.clone())
                .or_default()
                .push(conflict);
            if let Some(pid) = parent_by_task.get(&conflict.incoming_task_id) {
                conflicts_by_task.entry(pid.clone()).or_default().push(conflict);
            }
        }

        let mut jobs_by_task: HashMap<&str, &lokiro_store::RuntimeJob> = HashMap::new();
        for job in &active_jobs {
            jobs_by_task
                .entry(job.task_id.as_str())
                .and_modify(|prev| {
                    if job.updated_at > prev.updated_at {
                        *prev = job;
                    }
                })
                .or_insert(job);
        }

        let mut counts = WorkspaceTaskCounts::default();
        let mut summaries: Vec<TaskSessionSummary> = Vec::with_capacity(tasks.len());
        let mut ws_last_activity = ws.updated_at;

        for task in tasks {
            let child_count = child_counts.get(task.id.as_str()).copied().unwrap_or(0);
            let task_events = events_by_task
                .get(task.id.as_str())
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let active_job = jobs_by_task.get(task.id.as_str()).copied();

            let mut conversation_id = active_job.and_then(|j| j.conversation_id.clone());
            let mut conversation_state: Option<String> = None;
            let mut phase: Option<String> = active_job.map(|j| {
                if let Some(p) = read_nonempty_str(&j.payload_json, "phase")
                    && matches!(
                        p.as_str(),
                        "decomposing" | "executing" | "merging" | "optimizing"
                    )
                {
                    return p;
                }
                match j.job_kind {
                    lokiro_store::RuntimeJobKind::Decompose => "decomposing".to_string(),
                    lokiro_store::RuntimeJobKind::Step => {
                        if child_count > 0 {
                            "optimizing".to_string()
                        } else {
                            "executing".to_string()
                        }
                    }
                    lokiro_store::RuntimeJobKind::SharedGroup => "executing".to_string(),
                }
            });
            let mut active = active_job.is_some();
            let mut provider = active_job.and_then(|j| j.provider).or(task.preferred_provider);
            let mut transport = active_job.and_then(|j| j.transport);
            let mut model = active_job
                .and_then(|j| j.model.clone())
                .or_else(|| read_nonempty_str(&task.metadata, "model"));
            let mut shared_conversation =
                read_nonempty_str(&task.metadata, "shared_conversation_id").is_some()
                    || read_nonempty_str(&task.metadata, "parent_conversation_id").is_some();
            let mut shared_parent_task_id =
                read_nonempty_str(&task.metadata, "shared_context_group")
                    .or_else(|| task.parent_task_id.clone());
            let mut latest_summary = read_nonempty_str(&task.metadata, "decomposition_summary");
            let mut last_activity_at = task.updated_at;

            if let Some(job) = active_job
                && job.updated_at > last_activity_at
            {
                last_activity_at = job.updated_at;
            }

            for ev in task_events {
                if ev.created_at > last_activity_at {
                    last_activity_at = ev.created_at;
                }
                let is_parent_mapped_merge = ev.task_id.as_deref() != Some(task.id.as_str())
                    && ev.event_type.starts_with("worktree.");
                if !is_parent_mapped_merge {
                    if let Some(cid) = read_nonempty_str(&ev.payload, "conversation_id") {
                        conversation_id = Some(cid);
                    }
                    if let Some(p) = parse_provider_field(&ev.payload, "provider") {
                        provider = Some(p);
                    }
                    if let Some(tr) = parse_transport_field(&ev.payload, "transport") {
                        transport = Some(tr);
                    }
                    if let Some(m) = read_nonempty_str(&ev.payload, "actual_model")
                        .or_else(|| read_nonempty_str(&ev.payload, "effective_model"))
                        .or_else(|| read_nonempty_str(&ev.payload, "model"))
                    {
                        model = Some(m);
                    }
                    if ev
                        .payload
                        .get("shared_conversation")
                        .and_then(Value::as_bool)
                        == Some(true)
                    {
                        shared_conversation = true;
                    }
                    if let Some(pid) = read_nonempty_str(&ev.payload, "shared_parent_task_id") {
                        shared_parent_task_id = Some(pid);
                    }
                }
                if let Some(s) = read_nonempty_str(&ev.payload, "summary")
                    .or_else(|| read_nonempty_str(&ev.payload, "handoff_summary"))
                    .or_else(|| read_nonempty_str(&ev.payload, "message"))
                    .or_else(|| read_nonempty_str(&ev.payload, "error"))
                {
                    latest_summary = Some(s);
                }

                match ev.event_type.as_str() {
                    "task.decompose_dispatched" => {
                        phase = Some("decomposing".to_string());
                        active = true;
                        conversation_state = Some("starting".to_string());
                    }
                    "task.decompose_completed" => {
                        phase = Some("decomposing".to_string());
                        active = false;
                        conversation_state = Some("RUN_STATE_IDLE".to_string());
                    }
                    "task.decompose_failed" => {
                        phase = Some("decomposing".to_string());
                        active = false;
                        conversation_state = Some("failed".to_string());
                    }
                    "orchestrator.step_dispatched" => {
                        let ev_phase = read_nonempty_str(&ev.payload, "phase").filter(|p| {
                            matches!(
                                p.as_str(),
                                "decomposing" | "executing" | "merging" | "optimizing"
                            )
                        });
                        let is_rollup = read_nonempty_str(&ev.payload, "step_role").as_deref()
                            == Some("parent_rollup");
                        phase = Some(ev_phase.unwrap_or_else(|| {
                            if is_rollup {
                                "optimizing".to_string()
                            } else {
                                "executing".to_string()
                            }
                        }));
                        active = true;
                        conversation_state = Some("starting".to_string());
                    }
                    "task.claimed" => {
                        if phase.as_deref() != Some("optimizing") {
                            let ev_phase = read_nonempty_str(&ev.payload, "phase").filter(|p| {
                                matches!(
                                    p.as_str(),
                                    "decomposing" | "executing" | "merging" | "optimizing"
                                )
                            });
                            phase = Some(ev_phase.unwrap_or_else(|| "executing".to_string()));
                        }
                        active = true;
                        conversation_state = Some("starting".to_string());
                    }
                    "task.conversation_state" | "agent.conversation_state" => {
                        if let Some(ev_phase) = read_nonempty_str(&ev.payload, "phase")
                            && matches!(
                                ev_phase.as_str(),
                                "decomposing" | "executing" | "merging" | "optimizing"
                            )
                        {
                            phase = Some(ev_phase);
                        }
                        if let Some(st) = read_nonempty_str(&ev.payload, "run_state")
                            .or_else(|| read_nonempty_str(&ev.payload, "state"))
                        {
                            active = st == "RUN_STATE_RUNNING" || st == "starting";
                            conversation_state = Some(st);
                        }
                    }
                    "worktree.merge_started" => {
                        phase = Some("merging".to_string());
                        active = true;
                        conversation_state = Some("RUN_STATE_RUNNING".to_string());
                        if let (Some(branch), Some(target)) = (
                            read_nonempty_str(&ev.payload, "branch"),
                            read_nonempty_str(&ev.payload, "target_branch"),
                        ) {
                            latest_summary = Some(format!("Merging {branch} -> {target}"));
                        }
                    }
                    "worktree.merge_conflict" | "worktree.conflict_party_responded" => {
                        phase = Some("merging".to_string());
                        active = true;
                        conversation_state = Some("RUN_STATE_RUNNING".to_string());
                    }
                    "worktree.merge_conflict_escalated" | "worktree.merge_failed" => {
                        phase = Some("merging".to_string());
                        active = false;
                        conversation_state = Some("failed".to_string());
                    }
                    "worktree.merge_conflict_resolved" | "worktree.merged" => {
                        phase = Some("merging".to_string());
                        active = false;
                        conversation_state = Some("RUN_STATE_IDLE".to_string());
                        if ev.event_type == "worktree.merged"
                            && let (Some(branch), Some(target)) = (
                                read_nonempty_str(&ev.payload, "branch"),
                                read_nonempty_str(&ev.payload, "target_branch"),
                            )
                        {
                            latest_summary = Some(format!("Merged {branch} -> {target}"));
                        }
                    }
                    "task.handoff" | "task.released" | "task.completed" => {
                        active = false;
                        conversation_state = Some("RUN_STATE_IDLE".to_string());
                    }
                    "task.failed" => {
                        active = false;
                        conversation_state = Some("failed".to_string());
                    }
                    _ => {}
                }
            }

            if let Some(task_conflicts) = conflicts_by_task.get(task.id.as_str())
                && !matches!(task.status, TaskStatus::Done | TaskStatus::Cancelled)
                && !(active && phase.as_deref() == Some("optimizing"))
            {
                if task_conflicts
                    .iter()
                    .any(|c| c.status == lokiro_store::WorktreeConflictStatus::Resolving)
                {
                    phase = Some("merging".to_string());
                    active = true;
                    conversation_state = Some("RUN_STATE_RUNNING".to_string());
                } else if task_conflicts.iter().any(|c| {
                    matches!(
                        c.status,
                        lokiro_store::WorktreeConflictStatus::Escalated
                            | lokiro_store::WorktreeConflictStatus::Failed
                    )
                }) {
                    phase = Some("merging".to_string());
                    active = false;
                    conversation_state = Some("failed".to_string());
                }
            }

            if conversation_id.is_none() {
                conversation_id = read_nonempty_str(&task.metadata, "shared_conversation_id")
                    .or_else(|| read_nonempty_str(&task.metadata, "parent_conversation_id"))
                    .or_else(|| read_nonempty_str(&task.metadata, "decomposition_conversation_id"));
            }
            if provider.is_none() {
                provider = parse_provider_field(&task.metadata, "shared_conversation_provider");
            }
            if transport.is_none() {
                transport = parse_transport_field(&task.metadata, "shared_conversation_transport");
            }

            // Reconcile active flag with authoritative task status.
            if matches!(task.status, TaskStatus::Claimed | TaskStatus::Running) {
                active = true;
                if phase.is_none() || phase.as_deref() == Some("merging") {
                    phase = Some(if child_count > 0 {
                        "optimizing".to_string()
                    } else {
                        "executing".to_string()
                    });
                }
                if conversation_state.is_none() {
                    conversation_state = Some("RUN_STATE_RUNNING".to_string());
                }
            } else if matches!(
                task.status,
                TaskStatus::Done | TaskStatus::Cancelled | TaskStatus::Failed
            ) {
                active = false;
                if task.status == TaskStatus::Failed {
                    conversation_state = Some("failed".to_string());
                } else if task.status == TaskStatus::Cancelled {
                    conversation_state = Some("RUN_STATE_CANCELLING".to_string());
                } else if conversation_state.is_some() {
                    conversation_state = Some("RUN_STATE_IDLE".to_string());
                }
            } else if active_job.is_none()
                && matches!(phase.as_deref(), Some("executing" | "optimizing"))
            {
                active = false;
                if conversation_state.as_deref() == Some("RUN_STATE_RUNNING")
                    || conversation_state.as_deref() == Some("starting")
                {
                    conversation_state = Some("RUN_STATE_IDLE".to_string());
                }
            }

            if last_activity_at > ws_last_activity {
                ws_last_activity = last_activity_at;
            }

            counts.total += 1;
            if active || matches!(task.status, TaskStatus::Claimed | TaskStatus::Running) {
                counts.active += 1;
            }
            if task.status == TaskStatus::InReview {
                counts.in_review += 1;
            }
            if task.status == TaskStatus::Done {
                counts.done += 1;
            }
            if task.status == TaskStatus::Blocked {
                counts.blocked += 1;
            }

            if !include_done && matches!(task.status, TaskStatus::Done | TaskStatus::Cancelled) {
                continue;
            }

            let pending_count = approvals_by_task.get(task.id.as_str()).copied().unwrap_or(0);

            summaries.push(TaskSessionSummary {
                task,
                conversation_id,
                conversation_state,
                phase,
                active,
                provider,
                transport,
                model,
                shared_conversation,
                shared_parent_task_id,
                child_count,
                pending_approvals: pending_count,
                latest_summary,
                last_activity_at,
            });
        }

        summaries.sort_by(|a, b| {
            b.active
                .cmp(&a.active)
                .then_with(|| b.last_activity_at.cmp(&a.last_activity_at))
                .then_with(|| b.task.priority.cmp(&a.task.priority))
        });
        if let Some(limit) = q.limit_per_workspace {
            summaries.truncate(limit);
        }

        groups_with_ts.push((
            ws_last_activity,
            WorkspaceSessionGroup {
                workspace: ws,
                normalized_root_path,
                task_counts: counts,
                active_run_id,
                antigravity_project_id: binding.antigravity_project_id,
                host_antigravity_project_id: binding.host_antigravity_project_id,
                host_workspace_root: binding.host_workspace_root,
                project_binding_status: Some(binding.status),
                project_binding_warning: binding.warning,
                tasks: summaries,
            },
        ));
    }

    groups_with_ts.sort_by(|a, b| b.0.cmp(&a.0));
    let groups = groups_with_ts.into_iter().map(|(_, g)| g).collect();
    Ok(Json(WorkspaceSessionsResponse { workspaces: groups }))
}

async fn get_task_session(
    State(state): State<AppState>,
    AxumPath(task_id): AxumPath<String>,
) -> ApiResult<Json<TaskSessionDetailResponse>> {
    let task = state.store.get_task(&task_id).await?;
    let workspace = state.store.get_workspace(&task.workspace_id).await?;
    let all_tasks = state.store.list_tasks(&workspace.id, None).await?;
    let runs = state.store.list_runs(&workspace.id).await?;

    let parent_task = task
        .parent_task_id
        .as_deref()
        .and_then(|pid| all_tasks.iter().find(|t| t.id == pid).cloned());
    let child_tasks: Vec<TaskNode> = all_tasks
        .iter()
        .filter(|t| {
            t.parent_task_id.as_deref() == Some(task.id.as_str())
                && t.status != TaskStatus::Cancelled
        })
        .cloned()
        .collect();

    let shared_session =
        lookup_task_shared_session(&state.store, &workspace.id, &runs, &task).await;

    let all_events = state
        .store
        .list_latest_timeline(&workspace.id, None, None, None, Some(400))
        .await?;
    let events: Vec<AuditEvent> = all_events
        .into_iter()
        .filter(|ev| ev.task_id.as_deref() == Some(task.id.as_str()))
        .collect();

    let active_jobs = state
        .store
        .list_active_runtime_jobs(Some(&workspace.id))
        .await
        .unwrap_or_default();
    let active_conversation_id = active_jobs
        .iter()
        .filter(|j| j.task_id == task.id)
        .max_by_key(|j| j.updated_at)
        .and_then(|j| j.conversation_id.clone())
        .or_else(|| {
            events
                .iter()
                .rev()
                .find_map(|ev| read_nonempty_str(&ev.payload, "conversation_id"))
        })
        .or_else(|| shared_session.as_ref().map(|s| s.conversation_id.clone()))
        .or_else(|| read_nonempty_str(&task.metadata, "shared_conversation_id"))
        .or_else(|| read_nonempty_str(&task.metadata, "parent_conversation_id"))
        .or_else(|| read_nonempty_str(&task.metadata, "decomposition_conversation_id"));

    let all_channels = state.store.list_channels(&workspace.id, None).await?;
    let channels: Vec<DiscussionChannel> = all_channels
        .into_iter()
        .filter(|ch| is_task_channel(ch, &task.id))
        .collect();

    let mut messages = Vec::new();
    for ch in &channels {
        let mut ch_msgs = state
            .store
            .list_discussion_messages(&ch.id, None, Some(200))
            .await?;
        messages.append(&mut ch_msgs);
    }
    messages.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));

    let pending_approvals: Vec<ApprovalRequest> = state
        .store
        .list_approvals(&workspace.id, Some(ApprovalStatus::Pending))
        .await?
        .into_iter()
        .filter(|a| a.task_id.as_deref() == Some(task.id.as_str()))
        .collect();

    Ok(Json(TaskSessionDetailResponse {
        workspace,
        task,
        parent_task,
        child_tasks,
        active_conversation_id,
        shared_session,
        channels,
        messages,
        events,
        pending_approvals,
    }))
}

async fn post_task_session_message(
    State(state): State<AppState>,
    AxumPath(task_id): AxumPath<String>,
    Json(req): Json<PostTaskSessionMessageRequest>,
) -> ApiResult<(StatusCode, Json<PostTaskSessionMessageResponse>)> {
    if req.content.trim().is_empty() {
        return Err(LokiroError::Validation("message content must not be empty".into()).into());
    }
    let task = state.store.get_task(&task_id).await?;
    let sender_name = req
        .sender_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Human Director")
        .to_string();

    let channel = if let Some(ref ch_id) = req.channel_id {
        let ch = state.store.get_channel(ch_id).await?;
        if ch.workspace_id != task.workspace_id {
            return Err(LokiroError::PolicyViolation(format!(
                "channel '{}' belongs to workspace '{}', not task workspace '{}'",
                ch.id, ch.workspace_id, task.workspace_id
            ))
            .into());
        }
        ch
    } else {
        let all_channels = state.store.list_channels(&task.workspace_id, None).await?;
        let canonical_name = format!("task:{}", task.id);
        if let Some(existing) = all_channels
            .iter()
            .find(|c| c.name == canonical_name)
            .or_else(|| {
                all_channels
                    .iter()
                    .find(|c| c.participant_task_ids.iter().any(|id| id == &task.id))
            })
            .cloned()
        {
            existing
        } else {
            let new_channel = DiscussionChannel {
                id: Uuid::new_v4().to_string(),
                workspace_id: task.workspace_id.clone(),
                run_id: None,
                name: canonical_name,
                topic: format!("Session channel for task '{}'", task.title),
                participant_task_ids: vec![task.id.clone()],
                message_budget: 100,
                created_at: Utc::now(),
            };
            state.store.create_channel(new_channel).await?
        }
    };

    let sender_id = format!("human:{sender_name}");
    let (message, _) = state
        .store
        .post_discussion_message(
            &channel.id,
            &sender_id,
            &sender_name,
            SenderType::HumanDirector,
            Some(&task.id),
            req.content.trim(),
            None,
        )
        .await?;

    Ok((
        StatusCode::CREATED,
        Json(PostTaskSessionMessageResponse { channel, message }),
    ))
}

// =============================================================================
// Master Context
// =============================================================================

#[derive(Debug, Serialize)]
struct WorkspaceContextResponse {
    docs: Vec<MasterContextDoc>,
    proposals: Vec<ContextPatchProposal>,
}

async fn get_workspace_context(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<WorkspaceContextResponse>> {
    let _ = state.store.get_workspace(&id).await?;
    let docs = state.store.list_context_docs(&id).await?;
    let proposals = state.store.list_context_proposals(&id, None).await?;
    Ok(Json(WorkspaceContextResponse { docs, proposals }))
}

#[derive(Debug, Deserialize)]
struct CreateContextDocRequest {
    slug: String,
    title: String,
    content: String,
    #[serde(default)]
    pinned: bool,
    #[serde(default)]
    tags: Vec<String>,
    updated_by: Option<String>,
    summary: Option<String>,
}

async fn create_context_doc(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<CreateContextDocRequest>,
) -> ApiResult<(StatusCode, Json<MasterContextDoc>)> {
    let _ = state.store.get_workspace(&id).await?;
    if req.slug.trim().is_empty() {
        return Err(LokiroError::Validation("context doc slug must not be empty".into()).into());
    }
    let now = Utc::now();
    let doc = MasterContextDoc {
        id: Uuid::new_v4().to_string(),
        workspace_id: id,
        slug: req.slug.trim().to_string(),
        title: req.title,
        content: req.content,
        version: 1,
        pinned: req.pinned,
        tags: req.tags,
        updated_by: req
            .updated_by
            .unwrap_or_else(|| "human_director".to_string()),
        created_at: now,
        updated_at: now,
    };
    let summary = req.summary.as_deref().unwrap_or("initial revision");
    let created = state.store.create_context_doc(doc, summary).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn get_context_doc(
    State(state): State<AppState>,
    AxumPath(doc_id): AxumPath<String>,
) -> ApiResult<Json<MasterContextDoc>> {
    Ok(Json(state.store.get_context_doc(&doc_id).await?))
}

#[derive(Debug, Deserialize)]
struct UpdateContextDocRequest {
    title: Option<String>,
    content: Option<String>,
    pinned: Option<bool>,
    tags: Option<Vec<String>>,
    expected_version: Option<i64>,
    base_version: Option<i64>,
    summary: Option<String>,
    updated_by: Option<String>,
}

async fn update_context_doc(
    State(state): State<AppState>,
    AxumPath(doc_id): AxumPath<String>,
    Json(req): Json<UpdateContextDocRequest>,
) -> ApiResult<Json<MasterContextDoc>> {
    let existing = state.store.get_context_doc(&doc_id).await?;
    let base_version = req.base_version.or(req.expected_version);

    if let Some(expected) = base_version
        && existing.version != expected
    {
        return Err(LokiroError::Conflict(format!(
            "context doc '{doc_id}' version mismatch: expected {expected}, current {}",
            existing.version
        ))
        .into());
    }

    if req.title.is_some() || req.pinned.is_some() || req.tags.is_some() {
        state
            .store
            .update_context_doc_metadata(&doc_id, req.title.as_deref(), req.pinned, req.tags)
            .await?;
    }

    if let Some(content) = req.content {
        let ver = base_version.unwrap_or(existing.version);
        let author = req.updated_by.as_deref().unwrap_or("human_director");
        let summary = req.summary.as_deref().unwrap_or("updated via API");
        let (updated, _) = state
            .store
            .apply_context_revision(&doc_id, ver, &content, summary, author, None)
            .await?;
        return Ok(Json(updated));
    }

    Ok(Json(state.store.get_context_doc(&doc_id).await?))
}

async fn list_context_revisions(
    State(state): State<AppState>,
    AxumPath(doc_id): AxumPath<String>,
) -> ApiResult<Json<Vec<MasterContextRevision>>> {
    let _ = state.store.get_context_doc(&doc_id).await?;
    Ok(Json(state.store.list_context_revisions(&doc_id).await?))
}

#[derive(Debug, Deserialize)]
struct ProposalFilterQuery {
    status: Option<PatchStatus>,
}

async fn list_context_proposals(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<ProposalFilterQuery>,
) -> ApiResult<Json<Vec<ContextPatchProposal>>> {
    let _ = state.store.get_workspace(&id).await?;
    Ok(Json(
        state.store.list_context_proposals(&id, q.status).await?,
    ))
}

#[derive(Debug, Deserialize)]
struct ProposeContextPatchRequest {
    doc_id: String,
    base_version: i64,
    proposed_content: String,
    diff_summary: String,
    rationale: String,
    proposer_agent_id: Option<String>,
    task_id: Option<String>,
}

async fn propose_context_patch(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<ProposeContextPatchRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let _ = state.store.get_workspace(&id).await?;
    let (proposal, approval) = state
        .store
        .propose_context_patch(
            &id,
            &req.doc_id,
            req.base_version,
            &req.proposed_content,
            &req.diff_summary,
            &req.rationale,
            req.proposer_agent_id.as_deref(),
            req.task_id.as_deref(),
        )
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "proposal": proposal, "approval": approval })),
    ))
}

#[derive(Debug, Deserialize)]
struct ResolvePatchProposalRequest {
    decision: Option<String>,
    approve: Option<bool>,
    reviewed_by: Option<String>,
    review_comment: Option<String>,
}

async fn resolve_context_proposal(
    State(state): State<AppState>,
    AxumPath(proposal_id): AxumPath<String>,
    Json(req): Json<ResolvePatchProposalRequest>,
) -> ApiResult<Json<ContextPatchProposal>> {
    let approve = parse_decision(req.decision.as_deref(), req.approve)?;
    let reviewer = req.reviewed_by.as_deref().unwrap_or("human_director");
    let proposal = state.store.get_context_proposal(&proposal_id).await?;

    // If a linked pending ApprovalRequest exists, resolve via store.resolve_approval
    // so both tables (`approvals` and `context_patch_proposals`) stay consistent.
    let pending = state
        .store
        .list_approvals(&proposal.workspace_id, Some(ApprovalStatus::Pending))
        .await?;
    if let Some(app) = pending.into_iter().find(|a| {
        a.payload
            .get("proposal_id")
            .and_then(Value::as_str)
            .is_some_and(|pid| pid == proposal_id)
    }) {
        state
            .store
            .resolve_approval(&app.id, approve, reviewer, req.review_comment.as_deref())
            .await?;
        let _ = state
            .orchestrator_tx
            .send(OrchestratorCommand::ApprovalResolved {
                approval_id: app.id,
                approved: approve,
                continue_with_supplement: false,
                auto_redispatch: false,
            })
            .await;
        return Ok(Json(state.store.get_context_proposal(&proposal_id).await?));
    }

    let updated = state
        .store
        .resolve_context_patch(
            &proposal_id,
            approve,
            reviewer,
            req.review_comment.as_deref(),
        )
        .await?;
    Ok(Json(updated))
}

// =============================================================================
// Tasks & DAG Edges
// =============================================================================

#[derive(Debug, Deserialize)]
struct TaskFilterQuery {
    status: Option<TaskStatus>,
}

async fn list_tasks(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<TaskFilterQuery>,
) -> ApiResult<Json<Vec<TaskNode>>> {
    let _ = state.store.get_workspace(&id).await?;
    Ok(Json(state.store.list_tasks(&id, q.status).await?))
}

#[derive(Debug, Deserialize)]
struct CreateTaskRequest {
    title: String,
    #[serde(default)]
    description: String,
    status: Option<TaskStatus>,
    priority: Option<i32>,
    isolation_mode: Option<IsolationMode>,
    approval_policy: Option<ApprovalPolicy>,
    discovery_policy: Option<DiscoveryPolicy>,
    #[serde(default)]
    write_scope: Vec<String>,
    #[serde(default)]
    read_scope: Vec<String>,
    #[serde(default)]
    context_doc_ids: Vec<String>,
    assigned_agent_id: Option<String>,
    preferred_provider: Option<AgentProvider>,
    kanban_column: Option<String>,
    position_x: Option<f64>,
    position_y: Option<f64>,
    metadata: Option<Value>,
    created_by_type: Option<TaskAuthorType>,
    created_by_id: Option<String>,
    parent_task_id: Option<String>,
}

async fn create_task_in_workspace(
    state: &AppState,
    ws: &Workspace,
    req: CreateTaskRequest,
) -> ApiResult<TaskNode> {
    if req.title.trim().is_empty() {
        return Err(LokiroError::Validation("task title must not be empty".into()).into());
    }
    let status = req.status.unwrap_or(TaskStatus::Backlog);
    let created_by_type = req.created_by_type.unwrap_or(TaskAuthorType::Human);
    let created_by_id = req.created_by_id.unwrap_or_else(|| {
        if created_by_type == TaskAuthorType::Human {
            "human_director".to_string()
        } else {
            "agent_worker".to_string()
        }
    });
    let now = Utc::now();
    let task = TaskNode {
        id: Uuid::new_v4().to_string(),
        workspace_id: ws.id.clone(),
        title: req.title,
        description: req.description,
        status,
        priority: req.priority.unwrap_or(0),
        isolation_mode: req.isolation_mode.unwrap_or(ws.default_isolation),
        approval_policy: req.approval_policy.unwrap_or_default(),
        discovery_policy: req.discovery_policy.unwrap_or_default(),
        write_scope: req.write_scope,
        read_scope: req.read_scope,
        context_doc_ids: req.context_doc_ids,
        assigned_agent_id: req.assigned_agent_id,
        preferred_provider: req.preferred_provider,
        created_by_type,
        created_by_id,
        parent_task_id: req.parent_task_id,
        kanban_column: req
            .kanban_column
            .unwrap_or_else(|| status.as_str().to_string()),
        position_x: req.position_x.unwrap_or(0.0),
        position_y: req.position_y.unwrap_or(0.0),
        version: 1,
        metadata: req.metadata.unwrap_or_else(|| json!({})),
        created_at: now,
        updated_at: now,
    };
    Ok(state.store.create_task(task).await?)
}

async fn create_task(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<CreateTaskRequest>,
) -> ApiResult<(StatusCode, Json<TaskNode>)> {
    let ws = state.store.get_workspace(&id).await?;
    let created = create_task_in_workspace(&state, &ws, req).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn create_task_by_path(
    State(state): State<AppState>,
    Json(req): Json<CreateTaskByPathRequest>,
) -> ApiResult<(StatusCode, Json<CreateTaskByPathResponse>)> {
    if req.working_path.trim().is_empty() {
        return Err(LokiroError::Validation("working_path must not be empty".into()).into());
    }
    if req.task.title.trim().is_empty() {
        return Err(LokiroError::Validation("task title must not be empty".into()).into());
    }
    let (workspace, workspace_created, normalized_root_path) =
        resolve_or_create_workspace_in_store(
            &state.store,
            &req.working_path,
            req.workspace_name.as_deref(),
            req.workspace_description.as_deref(),
            req.default_isolation,
            req.antigravity_project_id.as_deref(),
        )
        .await?;
    let task = create_task_in_workspace(&state, &workspace, req.task).await?;
    Ok((
        StatusCode::CREATED,
        Json(CreateTaskByPathResponse {
            workspace,
            workspace_created,
            normalized_root_path,
            task,
        }),
    ))
}

#[derive(Debug, Deserialize)]
struct CreateSubtaskRequest {
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    created_by_type: Option<TaskAuthorType>,
    #[serde(default)]
    created_by_id: Option<String>,
    priority: Option<i32>,
    isolation_mode: Option<IsolationMode>,
    approval_policy: Option<ApprovalPolicy>,
    #[serde(default)]
    write_scope: Vec<String>,
    #[serde(default)]
    read_scope: Vec<String>,
    preferred_provider: Option<AgentProvider>,
    edge_kind: Option<EdgeKind>,
    metadata: Option<Value>,
}

async fn create_subtask(
    State(state): State<AppState>,
    AxumPath(parent_task_id): AxumPath<String>,
    Json(req): Json<CreateSubtaskRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let parent = state.store.get_task(&parent_task_id).await?;
    let created_by_type = req.created_by_type.unwrap_or(TaskAuthorType::Human);
    let created_by_id = req.created_by_id.unwrap_or_else(|| {
        if created_by_type == TaskAuthorType::Human {
            "human_director".to_string()
        } else {
            "agent_worker".to_string()
        }
    });
    let res = state
        .store
        .create_subtask(lokiro_store::CreateSubtaskInput {
            workspace_id: parent.workspace_id,
            parent_task_id,
            title: req.title,
            description: req.description,
            created_by_type,
            created_by_id,
            priority: req.priority,
            isolation_mode: req.isolation_mode,
            approval_policy: req.approval_policy,
            write_scope: req.write_scope,
            read_scope: req.read_scope,
            preferred_provider: req.preferred_provider,
            edge_kind: req.edge_kind,
            metadata: req.metadata,
        })
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "task": res.task,
            "edge": res.edge,
            "remaining_child_slots": res.remaining_child_slots,
            "max_children_per_parent": MAX_CHILDREN_PER_PARENT,
        })),
    ))
}

#[derive(Debug, Deserialize)]
struct DecomposeTaskRequest {
    max_subtasks: Option<usize>,
    hint: Option<String>,
    #[serde(default)]
    use_mock: bool,
    #[serde(default)]
    provider: Option<AgentProvider>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<ReasoningEffort>,
}

async fn decompose_task(
    State(state): State<AppState>,
    AxumPath(task_id): AxumPath<String>,
    Json(req): Json<DecomposeTaskRequest>,
) -> ApiResult<Json<orchestrator::DecomposeTaskOutcome>> {
    let parent = state.store.get_task(&task_id).await?;
    let clean_model = req
        .model
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let override_cfg =
        if req.provider.is_some() || clean_model.is_some() || req.effort.is_some() {
            Some(OrchestratorModelOverride {
                provider: req.provider,
                model: clean_model,
                effort: req.effort,
            })
        } else {
            None
        };
    let outcome = orchestrator::decompose_task_top_down(
        &state,
        &parent.workspace_id,
        &task_id,
        req.max_subtasks,
        req.hint.as_deref(),
        req.use_mock,
        override_cfg.as_ref(),
    )
    .await?;
    Ok(Json(outcome))
}

#[derive(Debug, Deserialize)]
struct DecomposeBatchRequest {
    task_ids: Vec<String>,
    max_subtasks: Option<usize>,
    hint: Option<String>,
    #[serde(default)]
    use_mock: bool,
    #[serde(default)]
    provider: Option<AgentProvider>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<ReasoningEffort>,
    max_parallel: Option<usize>,
}

async fn decompose_tasks_batch(
    State(state): State<AppState>,
    AxumPath(workspace_id): AxumPath<String>,
    Json(req): Json<DecomposeBatchRequest>,
) -> ApiResult<Json<orchestrator::BatchDecomposeOutcome>> {
    if req.task_ids.is_empty() {
        return Err(LokiroError::Validation("task_ids must not be empty".into()).into());
    }
    let clean_model = req
        .model
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let override_cfg =
        if req.provider.is_some() || clean_model.is_some() || req.effort.is_some() {
            Some(OrchestratorModelOverride {
                provider: req.provider,
                model: clean_model,
                effort: req.effort,
            })
        } else {
            None
        };
    let outcome = orchestrator::decompose_tasks_batch(
        &state,
        &workspace_id,
        &req.task_ids,
        req.max_subtasks,
        req.hint.as_deref(),
        req.use_mock,
        override_cfg.as_ref(),
        req.max_parallel,
    )
    .await?;
    Ok(Json(outcome))
}

#[derive(Debug, Deserialize)]
struct GenerateTaskTitleRequest {
    text: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    use_mock: bool,
    #[serde(default)]
    provider: Option<AgentProvider>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<ReasoningEffort>,
}

async fn generate_task_title(
    State(state): State<AppState>,
    AxumPath(workspace_id): AxumPath<String>,
    Json(req): Json<GenerateTaskTitleRequest>,
) -> ApiResult<Json<orchestrator::GenerateTaskTitleOutcome>> {
    let clean_model = req
        .model
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let override_cfg =
        if req.provider.is_some() || clean_model.is_some() || req.effort.is_some() {
            Some(OrchestratorModelOverride {
                provider: req.provider,
                model: clean_model,
                effort: req.effort,
            })
        } else {
            None
        };
    let outcome = orchestrator::generate_concise_task_title(
        &state,
        &workspace_id,
        &req.text,
        req.description.as_deref(),
        req.language.as_deref(),
        override_cfg.as_ref(),
        req.use_mock,
    )
    .await?;
    Ok(Json(outcome))
}

async fn get_task(
    State(state): State<AppState>,
    AxumPath(task_id): AxumPath<String>,
) -> ApiResult<Json<TaskNode>> {
    Ok(Json(state.store.get_task(&task_id).await?))
}

#[derive(Debug, Deserialize)]
struct UpdateTaskRequest {
    title: Option<String>,
    description: Option<String>,
    status: Option<TaskStatus>,
    priority: Option<i32>,
    isolation_mode: Option<IsolationMode>,
    approval_policy: Option<ApprovalPolicy>,
    discovery_policy: Option<DiscoveryPolicy>,
    write_scope: Option<Vec<String>>,
    read_scope: Option<Vec<String>>,
    context_doc_ids: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    assigned_agent_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    preferred_provider: Option<Option<AgentProvider>>,
    kanban_column: Option<String>,
    position_x: Option<f64>,
    position_y: Option<f64>,
    metadata: Option<Value>,
    expected_version: Option<i64>,
}

async fn update_task(
    State(state): State<AppState>,
    AxumPath(task_id): AxumPath<String>,
    Json(req): Json<UpdateTaskRequest>,
) -> ApiResult<Json<TaskNode>> {
    let patch = TaskUpdatePatch {
        title: req.title,
        description: req.description,
        status: req.status,
        priority: req.priority,
        isolation_mode: req.isolation_mode,
        approval_policy: req.approval_policy,
        discovery_policy: req.discovery_policy,
        write_scope: req.write_scope,
        read_scope: req.read_scope,
        context_doc_ids: req.context_doc_ids,
        assigned_agent_id: req.assigned_agent_id,
        preferred_provider: req.preferred_provider,
        kanban_column: req.kanban_column,
        position_x: req.position_x,
        position_y: req.position_y,
        metadata: req.metadata,
        expected_version: req.expected_version,
    };
    let status_requested = patch.status.is_some();
    let updated = state.store.update_task(&task_id, patch).await?;
    if status_requested && !matches!(updated.status, TaskStatus::Claimed | TaskStatus::Running) {
        let _ = state.lease_mgr.release_for_task(&updated.id);
        state.reconcile_workspace_leases(&updated.workspace_id).await;
    }
    Ok(Json(updated))
}

async fn delete_task(
    State(state): State<AppState>,
    AxumPath(task_id): AxumPath<String>,
) -> ApiResult<StatusCode> {
    let outcome = state.store.delete_task(&task_id).await?;
    for tid in &outcome.deleted_task_ids {
        let _ = state.lease_mgr.release_for_task(tid);
    }
    state.reconcile_workspace_leases(&outcome.workspace_id).await;

    for approval_id in &outcome.expired_approval_ids {
        let _ = state.relay_runtime_approval(approval_id, false).await;
    }

    if !outcome.deleted_task_ids.is_empty() {
        let deleted_set: std::collections::HashSet<&str> = outcome
            .deleted_task_ids
            .iter()
            .map(String::as_str)
            .collect();
        let mut in_flight = state.in_flight_steps.lock().await;
        in_flight.retain(|(_run_id, tid)| !deleted_set.contains(tid.as_str()));
    }

    if !outcome.orphaned_worktrees.is_empty() {
        orchestrator::cleanup_orphaned_worktree_records(&state, outcome.orphaned_worktrees).await;
    }

    Ok(StatusCode::NO_CONTENT)
}

async fn list_edges(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Vec<TaskEdge>>> {
    let _ = state.store.get_workspace(&id).await?;
    Ok(Json(state.store.list_edges(&id).await?))
}

#[derive(Debug, Deserialize)]
struct CreateEdgeRequest {
    from_task_id: String,
    to_task_id: String,
    kind: EdgeKind,
    condition: Option<String>,
}

async fn create_edge(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<CreateEdgeRequest>,
) -> ApiResult<(StatusCode, Json<TaskEdge>)> {
    let _ = state.store.get_workspace(&id).await?;
    let from = state.store.get_task(&req.from_task_id).await?;
    let to = state.store.get_task(&req.to_task_id).await?;
    if from.workspace_id != id || to.workspace_id != id {
        return Err(LokiroError::Validation(
            "edge endpoints must belong to the target workspace".into(),
        )
        .into());
    }
    if req.from_task_id == req.to_task_id {
        return Err(LokiroError::CycleDetected(vec![req.from_task_id]).into());
    }
    let edge = TaskEdge {
        id: Uuid::new_v4().to_string(),
        workspace_id: id,
        from_task_id: req.from_task_id,
        to_task_id: req.to_task_id,
        kind: req.kind,
        condition: req.condition,
        created_at: Utc::now(),
    };
    let created = state.store.create_edge(edge).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn delete_edge(
    State(state): State<AppState>,
    AxumPath(edge_id): AxumPath<String>,
) -> ApiResult<StatusCode> {
    state.store.delete_edge(&edge_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// =============================================================================
// Compiler & Workflow Runs
// =============================================================================

async fn compile_workspace(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(options): Json<CompileOptions>,
) -> ApiResult<Json<CompiledPlan>> {
    let ws = state.store.get_workspace(&id).await?;
    let tasks = state.store.list_tasks(&id, None).await?;
    let edges = state.store.list_edges(&id).await?;
    let docs = if options.include_pinned_context {
        state.store.list_context_docs(&id).await?
    } else {
        state
            .store
            .list_context_docs(&id)
            .await?
            .into_iter()
            .filter(|d| !d.pinned)
            .collect()
    };

    let mut plan =
        compile_workflow_with_docs(&tasks, &edges, &docs, &options.entry_task_ids, &options)?;

    let worktree_task_ids: Vec<String> = plan
        .waves
        .iter()
        .flat_map(|w| w.lanes.iter())
        .filter(|l| l.isolation_mode == IsolationMode::GitWorktree)
        .map(|l| l.task_id.clone())
        .collect();
    if !worktree_task_ids.is_empty() {
        let mut dirty = state
            .worktree_mgr
            .list_dirty_paths(Path::new(&ws.root_path))
            .await;
        if !dirty.is_empty() {
            dirty.sort();
            const MAX_DIRTY_EXAMPLES: usize = 5;
            let sample_paths = dirty
                .iter()
                .take(MAX_DIRTY_EXAMPLES)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            let extra = dirty.len().saturating_sub(MAX_DIRTY_EXAMPLES);
            let paths_detail = if extra > 0 {
                format!("{sample_paths}, +{extra} more")
            } else {
                sample_paths
            };
            plan.diagnostics.push(CompilerDiagnostic {
                code: "DIRTY_WORKSPACE_REPO".to_string(),
                severity: DiagnosticSeverity::Warning,
                message: format!(
                    "Workspace '{}' ({}) Git repository has {} uncommitted/untracked path(s): [{}]; git_worktree lanes branch from HEAD and will not include uncommitted edits (merge back may conflict).",
                    ws.name,
                    ws.root_path,
                    dirty.len(),
                    paths_detail
                ),
                task_ids: worktree_task_ids,
            });
        }
    }

    let _ = state
        .store
        .append_audit_event(
            &id,
            None,
            None,
            None,
            "run.compiled",
            "human_director",
            json!({
                "plan_hash": plan.plan_hash,
                "wave_count": plan.waves.len(),
                "has_errors": plan.has_errors,
            }),
        )
        .await;
    Ok(Json(plan))
}

#[derive(Debug, Deserialize)]
struct StartRunRequest {
    entry_task_ids: Vec<String>,
    max_parallel_per_wave: Option<usize>,
    #[serde(default = "default_true")]
    include_pinned_context: bool,
    triggered_by: Option<String>,
    #[serde(default)]
    dispatch_mock_agents: bool,
    #[serde(default)]
    dispatch_live_agents: bool,
    /// When true, resets already-completed/failed/blocked tasks in the entry subgraph to Ready
    /// before compiling and starting the run so every node in the subgraph executes fresh.
    #[serde(default)]
    reset_done_tasks: bool,
    #[serde(default)]
    default_provider: Option<AgentProvider>,
    #[serde(default)]
    default_model: Option<String>,
    #[serde(default)]
    default_effort: Option<ReasoningEffort>,
}

#[derive(Debug, Serialize)]
struct WorkflowRunDetail {
    run: WorkflowRun,
    steps: Vec<RunStep>,
}

async fn start_run(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<StartRunRequest>,
) -> ApiResult<(StatusCode, Json<WorkflowRunDetail>)> {
    let _ = state.store.get_workspace(&id).await?;
    let mut tasks = state.store.list_tasks(&id, None).await?;
    let edges = state.store.list_edges(&id).await?;
    let docs = if req.include_pinned_context {
        state.store.list_context_docs(&id).await?
    } else {
        state
            .store
            .list_context_docs(&id)
            .await?
            .into_iter()
            .filter(|d| !d.pinned)
            .collect()
    };

    let options = CompileOptions {
        entry_task_ids: req.entry_task_ids.clone(),
        max_parallel_per_wave: req.max_parallel_per_wave,
        include_pinned_context: req.include_pinned_context,
    };
    let mut plan = compile_workflow_with_docs(&tasks, &edges, &docs, &req.entry_task_ids, &options)?;

    if req.reset_done_tasks && !plan.has_errors {
        let mut reset_any = false;
        for tid in &plan.included_task_ids {
            if let Some(t) = tasks.iter().find(|t| &t.id == tid)
                && matches!(
                    t.status,
                    TaskStatus::Done | TaskStatus::Failed | TaskStatus::InReview | TaskStatus::Blocked
                )
            {
                let _ = state
                    .store
                    .update_task(
                        tid,
                        TaskUpdatePatch {
                            status: Some(TaskStatus::Ready),
                            assigned_agent_id: Some(None),
                            kanban_column: Some("ready".to_string()),
                            ..Default::default()
                        },
                    )
                    .await?;
                reset_any = true;
            }
        }
        if reset_any {
            tasks = state.store.list_tasks(&id, None).await?;
            plan = compile_workflow_with_docs(&tasks, &edges, &docs, &req.entry_task_ids, &options)?;
        }
    }

    let triggered_by = req.triggered_by.as_deref().unwrap_or("human_director");
    let (run, steps, _) = state.store.start_run(&id, plan, triggered_by).await?;
    state.reconcile_workspace_leases(&id).await;

    let clean_model = req
        .default_model
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let dispatch_mode = if req.dispatch_mock_agents {
        RunDispatchMode::Mock
    } else if req.dispatch_live_agents {
        RunDispatchMode::Live
    } else {
        RunDispatchMode::None
    };
    state
        .store
        .upsert_run_runtime_state(RunRuntimeState {
            run_id: run.id.clone(),
            workspace_id: id.clone(),
            dispatch_mode,
            decomposing: false,
            override_provider: req.default_provider,
            override_model: clean_model,
            override_effort: req.default_effort,
            recovery_attempts: 0,
            last_error: None,
            updated_at: Utc::now(),
        })
        .await?;

    if req.dispatch_mock_agents {
        let _ = state
            .orchestrator_tx
            .send(OrchestratorCommand::DispatchMock {
                run_id: run.id.clone(),
            })
            .await;
    } else if req.dispatch_live_agents {
        let _ = state
            .orchestrator_tx
            .send(OrchestratorCommand::DispatchLive {
                run_id: run.id.clone(),
            })
            .await;
    }

    Ok((StatusCode::CREATED, Json(WorkflowRunDetail { run, steps })))
}

async fn list_runs(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Vec<WorkflowRun>>> {
    let _ = state.store.get_workspace(&id).await?;
    Ok(Json(state.store.list_runs(&id).await?))
}

async fn get_run_detail(
    State(state): State<AppState>,
    AxumPath(run_id): AxumPath<String>,
) -> ApiResult<Json<WorkflowRunDetail>> {
    let run = state.store.get_run(&run_id).await?;
    let steps = state.store.list_run_steps(&run_id).await?;
    Ok(Json(WorkflowRunDetail { run, steps }))
}

async fn pause_run(
    State(state): State<AppState>,
    AxumPath(run_id): AxumPath<String>,
) -> ApiResult<Json<WorkflowRun>> {
    let run = state
        .store
        .update_run_status(&run_id, RunStatus::Paused, "human_director")
        .await?;
    Ok(Json(run))
}

async fn resume_run(
    State(state): State<AppState>,
    AxumPath(run_id): AxumPath<String>,
) -> ApiResult<Json<WorkflowRun>> {
    let run = state
        .store
        .update_run_status(&run_id, RunStatus::Running, "human_director")
        .await?;
    let _ = state
        .orchestrator_tx
        .send(OrchestratorCommand::RunResumed {
            run_id: run.id.clone(),
        })
        .await;
    Ok(Json(run))
}

async fn cancel_run(
    State(state): State<AppState>,
    AxumPath(run_id): AxumPath<String>,
) -> ApiResult<Json<WorkflowRun>> {
    let run = state
        .store
        .update_run_status(&run_id, RunStatus::Cancelled, "human_director")
        .await?;
    let _ = state.lease_mgr.release_for_run(&run_id);
    state.reconcile_workspace_leases(&run.workspace_id).await;
    let _ = state
        .orchestrator_tx
        .send(OrchestratorCommand::RunCancelled {
            run_id: run.id.clone(),
        })
        .await;
    Ok(Json(run))
}

async fn dispatch_mock_run(
    State(state): State<AppState>,
    AxumPath(run_id): AxumPath<String>,
) -> ApiResult<Json<WorkflowRunDetail>> {
    orchestrator::dispatch_mock_workers(&state, &run_id).await?;
    let run = state.store.get_run(&run_id).await?;
    let steps = state.store.list_run_steps(&run_id).await?;
    Ok(Json(WorkflowRunDetail { run, steps }))
}

async fn dispatch_live_run(
    State(state): State<AppState>,
    AxumPath(run_id): AxumPath<String>,
) -> ApiResult<Json<WorkflowRunDetail>> {
    orchestrator::dispatch_live_workers(&state, &run_id).await?;
    let run = state.store.get_run(&run_id).await?;
    let steps = state.store.list_run_steps(&run_id).await?;
    Ok(Json(WorkflowRunDetail { run, steps }))
}

async fn recover_run(
    State(state): State<AppState>,
    AxumPath(run_id): AxumPath<String>,
) -> ApiResult<Json<orchestrator::RecoveryReport>> {
    let report = orchestrator::recover_run(&state, &run_id).await?;
    if let Ok(run) = state.store.get_run(&run_id).await {
        state.reconcile_workspace_leases(&run.workspace_id).await;
    }
    Ok(Json(report))
}

#[derive(Debug, Deserialize)]
struct AuditQuery {
    run_id: Option<String>,
    after_seq: Option<i64>,
    limit: Option<usize>,
    event_type: Option<String>,
    latest: Option<bool>,
}

async fn get_run_timeline(
    State(state): State<AppState>,
    AxumPath(run_id): AxumPath<String>,
    Query(q): Query<AuditQuery>,
) -> ApiResult<Json<Vec<AuditEvent>>> {
    let run = state.store.get_run(&run_id).await?;
    let mut events = if q.latest.unwrap_or(false) {
        state
            .store
            .list_latest_timeline(
                &run.workspace_id,
                Some(&run_id),
                q.after_seq,
                q.event_type.as_deref(),
                q.limit,
            )
            .await?
    } else {
        state
            .store
            .list_timeline(
                &run.workspace_id,
                Some(&run_id),
                q.after_seq,
                q.event_type.as_deref(),
                q.limit,
            )
            .await?
    };
    orchestrator::enrich_audit_events(&state.store, &run.workspace_id, &mut events).await;
    Ok(Json(events))
}

async fn get_run_channels(
    State(state): State<AppState>,
    AxumPath(run_id): AxumPath<String>,
) -> ApiResult<Json<Vec<DiscussionChannel>>> {
    let run = state.store.get_run(&run_id).await?;
    Ok(Json(
        state
            .store
            .list_channels(&run.workspace_id, Some(&run_id))
            .await?,
    ))
}

#[derive(Debug, Deserialize)]
struct WorktreeConflictQuery {
    run_id: Option<String>,
}

async fn list_worktree_conflicts(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<WorktreeConflictQuery>,
) -> ApiResult<Json<Vec<WorktreeMergeConflictRecord>>> {
    let _ = state.store.get_workspace(&id).await?;
    Ok(Json(
        state
            .store
            .list_worktree_merge_conflicts(&id, q.run_id.as_deref())
            .await?,
    ))
}

#[derive(Debug, Default, Deserialize)]
struct RetryWorktreeConflictRequest {
    guidance: Option<String>,
}

async fn retry_worktree_conflict(
    State(state): State<AppState>,
    AxumPath(conflict_id): AxumPath<String>,
    body: Option<Json<RetryWorktreeConflictRequest>>,
) -> ApiResult<Json<WorktreeMergeConflictRecord>> {
    let rec = state.store.get_worktree_merge_conflict(&conflict_id).await?;
    if rec.status != lokiro_store::WorktreeConflictStatus::Resolved {
        let guidance = body
            .and_then(|Json(r)| r.guidance)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let _ = state
            .orchestrator_tx
            .send(OrchestratorCommand::RetryConflictResolution {
                conflict_id: conflict_id.clone(),
                human_guidance: guidance,
            })
            .await;
    }
    Ok(Json(rec))
}

// =============================================================================
// Bounded Discussions
// =============================================================================

#[derive(Debug, Deserialize)]
struct ChannelListQuery {
    run_id: Option<String>,
}

async fn list_workspace_channels(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<ChannelListQuery>,
) -> ApiResult<Json<Vec<DiscussionChannel>>> {
    let _ = state.store.get_workspace(&id).await?;
    Ok(Json(
        state.store.list_channels(&id, q.run_id.as_deref()).await?,
    ))
}

#[derive(Debug, Deserialize)]
struct MessagesQuery {
    since: Option<DateTime<Utc>>,
    limit: Option<usize>,
}

async fn list_channel_messages(
    State(state): State<AppState>,
    AxumPath(channel_id): AxumPath<String>,
    Query(q): Query<MessagesQuery>,
) -> ApiResult<Json<Vec<DiscussionMessage>>> {
    let _ = state.store.get_channel(&channel_id).await?;
    Ok(Json(
        state
            .store
            .list_discussion_messages(&channel_id, q.since, q.limit)
            .await?,
    ))
}

#[derive(Debug, Deserialize)]
struct PostChannelMessageRequest {
    content: String,
    sender_id: Option<String>,
    sender_name: Option<String>,
    sender_type: Option<SenderType>,
    task_id: Option<String>,
    reply_to_id: Option<String>,
}

async fn post_channel_message(
    State(state): State<AppState>,
    AxumPath(channel_id): AxumPath<String>,
    Json(req): Json<PostChannelMessageRequest>,
) -> ApiResult<(StatusCode, Json<DiscussionMessage>)> {
    if req.content.trim().is_empty() {
        return Err(LokiroError::Validation("message content must not be empty".into()).into());
    }
    let sender_type = req.sender_type.unwrap_or(SenderType::HumanDirector);
    let sender_name = req
        .sender_name
        .unwrap_or_else(|| "Human Director".to_string());

    let msg = if sender_type == SenderType::HumanDirector && req.task_id.is_none() {
        state
            .store
            .post_human_interjection(
                &channel_id,
                &sender_name,
                &req.content,
                req.reply_to_id.as_deref(),
            )
            .await?
    } else {
        let sender_id = req.sender_id.unwrap_or_else(|| match sender_type {
            SenderType::HumanDirector => format!("human:{sender_name}"),
            SenderType::System => "system".to_string(),
            SenderType::Agent => "agent:unknown".to_string(),
        });
        let (msg, _) = state
            .store
            .post_discussion_message(
                &channel_id,
                &sender_id,
                &sender_name,
                sender_type,
                req.task_id.as_deref(),
                &req.content,
                req.reply_to_id.as_deref(),
            )
            .await?;
        msg
    };

    Ok((StatusCode::CREATED, Json(msg)))
}

// =============================================================================
// Approvals
// =============================================================================

#[derive(Debug, Deserialize)]
struct ApprovalFilterQuery {
    workspace_id: Option<String>,
    status: Option<ApprovalStatus>,
}

async fn list_workspace_approvals(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<ApprovalFilterQuery>,
) -> ApiResult<Json<Vec<ApprovalRequest>>> {
    let _ = state.store.get_workspace(&id).await?;
    Ok(Json(state.store.list_approvals(&id, q.status).await?))
}

async fn list_all_approvals(
    State(state): State<AppState>,
    Query(q): Query<ApprovalFilterQuery>,
) -> ApiResult<Json<Vec<ApprovalRequest>>> {
    if let Some(ws_id) = q.workspace_id {
        return Ok(Json(state.store.list_approvals(&ws_id, q.status).await?));
    }
    let workspaces = state.store.list_workspaces().await?;
    let mut out = Vec::new();
    for ws in workspaces {
        out.extend(state.store.list_approvals(&ws.id, q.status).await?);
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.created_at));
    Ok(Json(out))
}

#[derive(Debug, Deserialize)]
struct ResolveApprovalRequest {
    decision: Option<String>,
    approve: Option<bool>,
    decided_by: Option<String>,
    decision_note: Option<String>,
    human_note: Option<String>,
    supplement: Option<String>,
    auto_redispatch: Option<bool>,
}

enum ApprovalResolutionKind {
    Approved,
    Rejected,
    ContinueWithSupplement,
}

fn parse_approval_resolution(
    decision: Option<&str>,
    approve: Option<bool>,
) -> ApiResult<ApprovalResolutionKind> {
    if let Some(d) = decision
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
    {
        return match d.as_str() {
            "approved" | "approve" | "accept" => Ok(ApprovalResolutionKind::Approved),
            "rejected" | "reject" | "decline" => Ok(ApprovalResolutionKind::Rejected),
            "continue"
            | "supplement"
            | "revise"
            | "request_changes"
            | "continue_with_supplement" => Ok(ApprovalResolutionKind::ContinueWithSupplement),
            other => Err(LokiroError::Validation(format!(
                "invalid decision '{other}', expected approved, rejected, or continue"
            ))
            .into()),
        };
    }
    match approve {
        Some(true) => Ok(ApprovalResolutionKind::Approved),
        Some(false) => Ok(ApprovalResolutionKind::Rejected),
        None => Err(LokiroError::Validation("missing decision or approve field".into()).into()),
    }
}

async fn resolve_approval(
    State(state): State<AppState>,
    AxumPath(approval_id): AxumPath<String>,
    Json(req): Json<ResolveApprovalRequest>,
) -> ApiResult<Json<ApprovalRequest>> {
    let resolution = parse_approval_resolution(req.decision.as_deref(), req.approve)?;
    let decided_by = req.decided_by.as_deref().unwrap_or("human_director");
    let note = req
        .supplement
        .as_deref()
        .or(req.decision_note.as_deref())
        .or(req.human_note.as_deref());

    match resolution {
        ApprovalResolutionKind::ContinueWithSupplement => {
            let supplement = note
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    LokiroError::Validation(
                        "supplement text is required when continuing an approval".into(),
                    )
                })?;
            let updated = state
                .store
                .continue_approval_with_supplement(&approval_id, decided_by, supplement)
                .await?;
            state.reconcile_workspace_leases(&updated.workspace_id).await;
            state.relay_runtime_approval(&approval_id, false).await;
            let _ = state
                .orchestrator_tx
                .send(OrchestratorCommand::ApprovalResolved {
                    approval_id,
                    approved: false,
                    continue_with_supplement: true,
                    auto_redispatch: req.auto_redispatch.unwrap_or(true),
                })
                .await;
            Ok(Json(updated))
        }
        ApprovalResolutionKind::Approved | ApprovalResolutionKind::Rejected => {
            let approve = matches!(resolution, ApprovalResolutionKind::Approved);
            // Guard against concurrent wave advancement between marking a TaskCompletion task
            // `Done` and finishing its deferred Git worktree merge / conflict resolution.
            let pending_merge_key = if approve {
                state
                    .store
                    .get_approval(&approval_id)
                    .await
                    .ok()
                    .and_then(|a| {
                        if a.kind == lokiro_core::ApprovalKind::TaskCompletion {
                            a.run_id.zip(a.task_id)
                        } else {
                            None
                        }
                    })
            } else {
                None
            };
            if let Some((ref rid, ref tid)) = pending_merge_key {
                crate::orchestrator::mark_approval_merge_pending(rid, tid).await;
            }
            let updated = match state
                .store
                .resolve_approval_with_options(&approval_id, approve, decided_by, note, false)
                .await
            {
                Ok(u) => u,
                Err(err) => {
                    if let Some((ref rid, ref tid)) = pending_merge_key {
                        crate::orchestrator::clear_approval_merge_pending(rid, tid).await;
                    }
                    return Err(err.into());
                }
            };
            state.reconcile_workspace_leases(&updated.workspace_id).await;

            // Immediately wake any waiting runtime adapter oneshot channel and notify orchestrator
            // so any deferred Git worktree merge finishes BEFORE unlocking the next wave.
            state.relay_runtime_approval(&approval_id, approve).await;
            let _ = state
                .orchestrator_tx
                .send(OrchestratorCommand::ApprovalResolved {
                    approval_id,
                    approved: approve,
                    continue_with_supplement: false,
                    auto_redispatch: false,
                })
                .await;

            Ok(Json(updated))
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct SummarizeApprovalRequest {
    #[serde(default)]
    provider: Option<AgentProvider>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<ReasoningEffort>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    use_mock: bool,
}

#[derive(Debug, Serialize)]
struct SummarizeApprovalResponse {
    approval: ApprovalRequest,
    summary: orchestrator::ApprovalAiSummary,
}

async fn summarize_approval(
    State(state): State<AppState>,
    AxumPath(approval_id): AxumPath<String>,
    Json(req): Json<SummarizeApprovalRequest>,
) -> ApiResult<Json<SummarizeApprovalResponse>> {
    let clean_model = req
        .model
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let override_cfg =
        if req.provider.is_some() || clean_model.is_some() || req.effort.is_some() {
            Some(OrchestratorModelOverride {
                provider: req.provider,
                model: clean_model,
                effort: req.effort,
            })
        } else {
            None
        };
    let (approval, summary) = orchestrator::summarize_approval_with_model(
        &state,
        &approval_id,
        override_cfg.as_ref(),
        req.language.as_deref(),
        req.use_mock,
    )
    .await?;
    Ok(Json(SummarizeApprovalResponse { approval, summary }))
}

async fn submit_approval_summary(
    State(state): State<AppState>,
    AxumPath(approval_id): AxumPath<String>,
    Json(req): Json<orchestrator::SubmitApprovalSummaryInput>,
) -> ApiResult<Json<SummarizeApprovalResponse>> {
    let (approval, summary) =
        orchestrator::submit_approval_summary(&state, &approval_id, req).await?;
    Ok(Json(SummarizeApprovalResponse { approval, summary }))
}

#[derive(Debug, Default, Deserialize)]
struct SummarizePendingApprovalsRequest {
    #[serde(default)]
    provider: Option<AgentProvider>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<ReasoningEffort>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    force: bool,
    #[serde(default)]
    use_mock: bool,
}

#[derive(Debug, Serialize)]
struct SummarizePendingApprovalsResponse {
    workspace_id: String,
    summarized: Vec<ApprovalRequest>,
    skipped_count: usize,
    failed_count: usize,
}

async fn summarize_pending_approvals(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<SummarizePendingApprovalsRequest>,
) -> ApiResult<Json<SummarizePendingApprovalsResponse>> {
    let _ = state.store.get_workspace(&id).await?;
    let pending = state
        .store
        .list_approvals(&id, Some(ApprovalStatus::Pending))
        .await?;

    let clean_model = req
        .model
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let override_cfg =
        if req.provider.is_some() || clean_model.is_some() || req.effort.is_some() {
            Some(OrchestratorModelOverride {
                provider: req.provider,
                model: clean_model,
                effort: req.effort,
            })
        } else {
            None
        };

    let mut to_summarize = Vec::new();
    let mut skipped_count = 0usize;
    for app in pending {
        let has_summary = app
            .payload
            .get("ai_summary")
            .and_then(|v| v.get("conclusion"))
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        if !req.force && has_summary {
            skipped_count += 1;
        } else {
            to_summarize.push(app.id);
        }
    }

    let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(3));
    let mut join_set = tokio::task::JoinSet::new();
    for app_id in to_summarize {
        let st = state.clone();
        let ov = override_cfg.clone();
        let lang = req.language.clone();
        let use_mock = req.use_mock;
        let permit = sem.clone().acquire_owned().await.map_err(|_| {
            LokiroError::Runtime("approval summarizer semaphore closed".to_string())
        })?;
        join_set.spawn(async move {
            let _permit = permit;
            orchestrator::summarize_approval_with_model(
                &st,
                &app_id,
                ov.as_ref(),
                lang.as_deref(),
                use_mock,
            )
            .await
        });
    }

    let mut summarized = Vec::new();
    let mut failed_count = 0usize;
    while let Some(res) = join_set.join_next().await {
        match res {
            Ok(Ok((updated, _summary))) => summarized.push(updated),
            Ok(Err(err)) => {
                failed_count += 1;
                tracing::warn!(error = %err, "summarize_pending_approvals item failed");
            }
            Err(err) => {
                failed_count += 1;
                tracing::warn!(error = %err, "summarize_pending_approvals join failed");
            }
        }
    }

    Ok(Json(SummarizePendingApprovalsResponse {
        workspace_id: id,
        summarized,
        skipped_count,
        failed_count,
    }))
}

// =============================================================================
// Agents & Leases
// =============================================================================

#[derive(Debug, Deserialize)]
struct OptionalWorkspaceQuery {
    workspace_id: Option<String>,
}

async fn list_workspace_agents(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Vec<AgentInfo>>> {
    let _ = state.store.get_workspace(&id).await?;
    Ok(Json(state.store.list_agents(&id).await?))
}

async fn list_all_agents(
    State(state): State<AppState>,
    Query(q): Query<OptionalWorkspaceQuery>,
) -> ApiResult<Json<Vec<AgentInfo>>> {
    if let Some(ws_id) = q.workspace_id {
        return Ok(Json(state.store.list_agents(&ws_id).await?));
    }
    let workspaces = state.store.list_workspaces().await?;
    let mut out = Vec::new();
    for ws in workspaces {
        out.extend(state.store.list_agents(&ws.id).await?);
    }
    Ok(Json(out))
}

async fn list_workspace_leases(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Vec<FileLease>>> {
    let _ = state.store.get_workspace(&id).await?;
    Ok(Json(state.store.list_active_leases(&id).await?))
}

async fn list_all_leases(
    State(state): State<AppState>,
    Query(q): Query<OptionalWorkspaceQuery>,
) -> ApiResult<Json<Vec<FileLease>>> {
    if let Some(ws_id) = q.workspace_id {
        return Ok(Json(state.store.list_active_leases(&ws_id).await?));
    }
    let workspaces = state.store.list_workspaces().await?;
    let mut out = Vec::new();
    for ws in workspaces {
        out.extend(state.store.list_active_leases(&ws.id).await?);
    }
    Ok(Json(out))
}

async fn release_lease(
    State(state): State<AppState>,
    AxumPath(lease_id): AxumPath<String>,
) -> ApiResult<StatusCode> {
    state
        .store
        .release_lease(&lease_id, "human_director")
        .await?;
    let _ = state.lease_mgr.release_by_id(&lease_id);
    Ok(StatusCode::NO_CONTENT)
}

// =============================================================================
// Connectors
// =============================================================================

#[derive(Debug, Serialize)]
struct RuntimeToolHealth {
    name: &'static str,
    available: bool,
    version: Option<String>,
    path: Option<String>,
    detail: Option<String>,
}

/// Structured model preset option serialized on [`ProviderModelPreset::model_options`].
#[derive(Debug, Serialize)]
struct ProviderModelOption {
    id: &'static str,
    label: &'static str,
    mapped_tier: Option<&'static str>,
    description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    tier: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    maps_to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_effort: Option<ReasoningEffort>,
}

#[derive(Debug, Serialize)]
struct ProviderModelPreset {
    provider: AgentProvider,
    label: &'static str,
    default_transport: AgentTransport,
    supported_transports: Vec<AgentTransport>,
    models: Vec<&'static str>,
    model_options: Vec<ProviderModelOption>,
    efforts: Vec<ReasoningEffort>,
    #[serde(skip_serializing_if = "Option::is_none")]
    effort_tier_map: Option<BTreeMap<&'static str, &'static str>>,
    default_model: &'static str,
    default_effort: Option<ReasoningEffort>,
}

#[derive(Debug, Serialize)]
struct ConnectorsStatusResponse {
    mcp_http_url: String,
    antigravity_config_path: Option<String>,
    antigravity_configured: bool,
    antigravity_config_json: String,
    codex_mcp_add_command: String,
    runtimes: Vec<RuntimeToolHealth>,
    env_keys: HashMap<String, bool>,
    profiles: Vec<ConnectorProfile>,
    provider_presets: Vec<ProviderModelPreset>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    antigravity_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    host_antigravity_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    host_workspace_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project_binding_status: Option<WorkspaceProjectBindingStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project_binding_warning: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ConnectorsStatusQuery {
    workspace_id: Option<String>,
    workspace_path: Option<String>,
}

async fn get_workspace_connectors_status(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<ConnectorsStatusResponse>> {
    let ws = state.store.get_workspace(&id).await?;
    let profiles = state.store.list_connector_profiles(&id).await?;
    let session = resolve_antigravity_session_info(&state).await;
    let binding = evaluate_workspace_antigravity_binding(
        &ws,
        &[],
        session.host_project_id.as_deref(),
        session.host_workspace_root.as_deref(),
    );
    Ok(Json(
        build_connectors_status(
            Path::new(&binding.normalized_root_path),
            state.http_port,
            profiles,
            Some(&binding),
            &session,
        )
        .await,
    ))
}

async fn get_global_connectors_status(
    State(state): State<AppState>,
    Query(q): Query<ConnectorsStatusQuery>,
) -> ApiResult<Json<ConnectorsStatusResponse>> {
    let session = resolve_antigravity_session_info(&state).await;
    let (root, profiles, ws_opt) = if let Some(ws_id) = q.workspace_id {
        let ws = state.store.get_workspace(&ws_id).await?;
        let profs = state.store.list_connector_profiles(&ws_id).await?;
        (
            PathBuf::from(resolve_local_workspace_root_path(&ws.root_path)),
            profs,
            Some(ws),
        )
    } else if let Some(path) = q.workspace_path {
        (
            PathBuf::from(resolve_local_workspace_root_path(&path)),
            Vec::new(),
            None,
        )
    } else if let Some(first) = state.store.list_workspaces().await?.into_iter().next() {
        let profs = state.store.list_connector_profiles(&first.id).await?;
        (
            PathBuf::from(resolve_local_workspace_root_path(&first.root_path)),
            profs,
            Some(first),
        )
    } else {
        (
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            Vec::new(),
            None,
        )
    };
    let binding = ws_opt.as_ref().map(|ws| {
        evaluate_workspace_antigravity_binding(
            ws,
            &[],
            session.host_project_id.as_deref(),
            session.host_workspace_root.as_deref(),
        )
    });
    Ok(Json(
        build_connectors_status(&root, state.http_port, profiles, binding.as_ref(), &session).await,
    ))
}

/// Converts a unified `lokiro-runtime` [`AntigravityModelPreset`] into a [`ProviderModelOption`].
fn build_antigravity_model_option(
    preset: &AntigravityModelPreset,
    _all_presets: &[AntigravityModelPreset],
) -> ProviderModelOption {
    let tier_str = preset.tier.as_str();
    let (kind, maps_to, description) = if preset.is_abstract_tier {
        let target_text = match tier_str {
            "pro" => "gemini-4-hydrogen-tiered-xhigh (server pro tier)",
            "flash" => "gemini-4-hydrogen-tiered-high (server flash tier)",
            "flash_lite" => "gemini-3.5-flash-lite (Gemini 3.5 Flash Lite)",
            _ => tier_str,
        };
        (
            "tier",
            Some(target_text.to_string()),
            format!(
                "{} (default effort: {}); server-managed '{}' tier routes to {target_text}",
                preset.display_name,
                preset.default_effort.as_str(),
                tier_str
            ),
        )
    } else if preset.map_to_tier_on_create {
        (
            "model",
            Some(format!("{tier_str} (Conversation) / {} (CLI)", preset.id)),
            format!(
                "{} (default effort: {}); ConversationService maps to '{}' tier and CLI uses '{}'",
                preset.display_name,
                preset.default_effort.as_str(),
                tier_str,
                preset.id
            ),
        )
    } else {
        let fallback_chain = if tier_str == "pro" && preset.id != "gemini-4-neon-high" {
            "gemini-4-neon-high -> pro".to_string()
        } else {
            tier_str.to_string()
        };
        (
            "model",
            Some(format!("{} (fallback -> {fallback_chain})", preset.id)),
            format!(
                "{} (default effort: {}); sends concrete model ID '{}' directly and falls back to {fallback_chain} only if rejected",
                preset.display_name,
                preset.default_effort.as_str(),
                preset.id,
            ),
        )
    };

    ProviderModelOption {
        id: preset.id,
        label: preset.display_name,
        mapped_tier: Some(tier_str),
        description,
        tier: Some(tier_str),
        kind: Some(kind),
        maps_to,
        default_effort: Some(preset.default_effort),
    }
}

/// Builds a [`ProviderModelOption`] for non-Antigravity provider presets.
fn static_model_option(
    id: &'static str,
    label: &'static str,
    mapped_tier: Option<&'static str>,
    description: &str,
    default_effort: Option<ReasoningEffort>,
) -> ProviderModelOption {
    ProviderModelOption {
        id,
        label,
        mapped_tier,
        description: description.to_string(),
        tier: mapped_tier,
        kind: Some("model"),
        maps_to: None,
        default_effort,
    }
}

impl ProviderModelPreset {
    fn with_models_from_options(mut self) -> Self {
        self.models = self.model_options.iter().map(|opt| opt.id).collect();
        self
    }
}

fn default_provider_presets() -> Vec<ProviderModelPreset> {
    let agy_presets = antigravity_model_presets();
    let agy_options: Vec<ProviderModelOption> = agy_presets
        .iter()
        .map(|preset| build_antigravity_model_option(preset, agy_presets))
        .collect();
    let agy_effort_tier_map: BTreeMap<&'static str, &'static str> = ANTIGRAVITY_SUPPORTED_EFFORTS
        .iter()
        .map(|effort| {
            (
                effort.as_str(),
                antigravity_tier_for_effort(Some(*effort)).as_str(),
            )
        })
        .collect();

    vec![
        ProviderModelPreset {
            provider: AgentProvider::Antigravity,
            label: "Antigravity (Subscription / CLI)",
            default_transport: AgentTransport::AntigravityConversation,
            supported_transports: vec![
                AgentTransport::AntigravityConversation,
                AgentTransport::McpStreamableHttp,
                AgentTransport::McpStdio,
                AgentTransport::AntigravityCli,
            ],
            models: antigravity_preset_model_ids(),
            model_options: agy_options,
            efforts: ANTIGRAVITY_SUPPORTED_EFFORTS.to_vec(),
            effort_tier_map: Some(agy_effort_tier_map),
            default_model: DEFAULT_ANTIGRAVITY_MODEL,
            default_effort: Some(DEFAULT_ANTIGRAVITY_EFFORT),
        },
        ProviderModelPreset {
            provider: AgentProvider::Codex,
            label: "Codex (Subscription CLI / App-Server / API)",
            default_transport: AgentTransport::McpStreamableHttp,
            supported_transports: vec![
                AgentTransport::McpStreamableHttp,
                AgentTransport::McpStdio,
                AgentTransport::CodexAppServer,
                AgentTransport::CodexExec,
                AgentTransport::CodexApi,
            ],
            models: Vec::new(),
            model_options: vec![
                static_model_option(
                    "codex/gpt-6.2-sol",
                    "Codex GPT-6.2 Sol",
                    None,
                    "Default Codex flagship coding model",
                    Some(ReasoningEffort::High),
                ),
                static_model_option(
                    "gpt-6.1-sol",
                    "GPT-6.1 Sol",
                    None,
                    "Previous Codex 6.1 Sol model",
                    Some(ReasoningEffort::High),
                ),
                static_model_option(
                    "gpt-5-codex",
                    "GPT-5 Codex",
                    None,
                    "GPT-5 Codex software engineering model",
                    Some(ReasoningEffort::High),
                ),
                static_model_option(
                    "o3",
                    "OpenAI o3",
                    None,
                    "Deep reasoning OpenAI o3 model",
                    Some(ReasoningEffort::High),
                ),
                static_model_option(
                    DEFAULT_CODEX_API_MODEL,
                    "GPT-4.1 (Codex API Default)",
                    None,
                    "Default model when using direct Codex API (`codex_api`) transport",
                    Some(ReasoningEffort::Medium),
                ),
            ],
            efforts: vec![
                ReasoningEffort::Minimal,
                ReasoningEffort::Low,
                ReasoningEffort::Medium,
                ReasoningEffort::High,
                ReasoningEffort::XHigh,
                ReasoningEffort::Max,
            ],
            effort_tier_map: None,
            default_model: "codex/gpt-6.2-sol",
            default_effort: Some(ReasoningEffort::High),
        }
        .with_models_from_options(),
        ProviderModelPreset {
            provider: AgentProvider::Gemini,
            label: "Gemini API",
            default_transport: AgentTransport::GeminiApi,
            supported_transports: vec![
                AgentTransport::GeminiApi,
                AgentTransport::McpStreamableHttp,
            ],
            models: Vec::new(),
            model_options: vec![
                static_model_option(
                    "gemini-2.5-pro",
                    "Gemini 2.5 Pro",
                    Some("pro"),
                    "Flagship Gemini 2.5 Pro model for complex reasoning and coding",
                    Some(ReasoningEffort::High),
                ),
                static_model_option(
                    DEFAULT_GEMINI_MODEL,
                    "Gemini 2.5 Flash",
                    Some("flash"),
                    "Fast balanced Gemini 2.5 Flash model (default Gemini API model)",
                    Some(ReasoningEffort::Medium),
                ),
                static_model_option(
                    "gemini-2.5-flash-lite",
                    "Gemini 2.5 Flash-Lite",
                    Some("flash_lite"),
                    "Lightweight ultra-fast Gemini 2.5 Flash-Lite model",
                    Some(ReasoningEffort::Minimal),
                ),
            ],
            efforts: vec![
                ReasoningEffort::Minimal,
                ReasoningEffort::Low,
                ReasoningEffort::Medium,
                ReasoningEffort::High,
                ReasoningEffort::Max,
            ],
            effort_tier_map: None,
            default_model: DEFAULT_GEMINI_MODEL,
            default_effort: Some(ReasoningEffort::Medium),
        }
        .with_models_from_options(),
        ProviderModelPreset {
            provider: AgentProvider::Claude,
            label: "Claude / External MCP",
            default_transport: AgentTransport::McpStreamableHttp,
            supported_transports: vec![AgentTransport::McpStreamableHttp, AgentTransport::McpStdio],
            models: Vec::new(),
            model_options: vec![
                static_model_option(
                    "claude-sonnet-4",
                    "Claude Sonnet 4",
                    None,
                    "Balanced Claude Sonnet 4 model (default)",
                    Some(ReasoningEffort::High),
                ),
                static_model_option(
                    "claude-opus-4",
                    "Claude Opus 4",
                    None,
                    "High-capability Claude Opus 4 model",
                    Some(ReasoningEffort::High),
                ),
            ],
            efforts: vec![
                ReasoningEffort::Low,
                ReasoningEffort::Medium,
                ReasoningEffort::High,
                ReasoningEffort::Max,
            ],
            effort_tier_map: None,
            default_model: "claude-sonnet-4",
            default_effort: Some(ReasoningEffort::High),
        }
        .with_models_from_options(),
        ProviderModelPreset {
            provider: AgentProvider::Custom,
            label: "Custom MCP Client",
            default_transport: AgentTransport::McpStreamableHttp,
            supported_transports: vec![
                AgentTransport::McpStreamableHttp,
                AgentTransport::McpStdio,
                AgentTransport::InProcess,
            ],
            models: vec![],
            model_options: vec![],
            efforts: vec![
                ReasoningEffort::Minimal,
                ReasoningEffort::Low,
                ReasoningEffort::Medium,
                ReasoningEffort::High,
                ReasoningEffort::XHigh,
                ReasoningEffort::Max,
            ],
            effort_tier_map: None,
            default_model: "",
            default_effort: None,
        },
    ]
}

async fn build_connectors_status(
    root_path: &Path,
    port: u16,
    profiles: Vec<ConnectorProfile>,
    binding: Option<&WorkspaceAntigravityBinding>,
    session: &AntigravitySessionInfo,
) -> ConnectorsStatusResponse {
    let health = detect_local_runtimes().await;
    let config_path = root_path.join(".agents").join("mcp_config.json");
    let config_exists_text = tokio::fs::read_to_string(&config_path).await.ok();
    let antigravity_configured = config_exists_text
        .as_deref()
        .is_some_and(|raw| raw.contains("lokiro"));

    let rendered = serde_json::to_string_pretty(&AntigravityConnector::render_mcp_config(port))
        .unwrap_or_default();

    let mut env_keys = HashMap::new();
    env_keys.insert("OPENAI_API_KEY".to_string(), health.openai_api_key_present);
    env_keys.insert("GEMINI_API_KEY".to_string(), health.gemini_api_key_present);

    ConnectorsStatusResponse {
        mcp_http_url: AntigravityConnector::mcp_url(port),
        antigravity_config_path: Some(config_path.to_string_lossy().into_owned()),
        antigravity_configured,
        antigravity_config_json: config_exists_text.unwrap_or(rendered),
        codex_mcp_add_command: AntigravityConnector::codex_mcp_add_command(port),
        runtimes: vec![
            RuntimeToolHealth {
                name: "git",
                available: health.git.available,
                version: health.git.version,
                path: health.git.path.map(|p| p.to_string_lossy().into_owned()),
                detail: None,
            },
            RuntimeToolHealth {
                name: "codex",
                available: health.codex.available,
                version: health.codex.version,
                path: health.codex.path.map(|p| p.to_string_lossy().into_owned()),
                detail: Some("Official Codex CLI / App-Server".to_string()),
            },
            RuntimeToolHealth {
                name: "agy",
                available: health.agy.available,
                version: health.agy.version,
                path: health.agy.path.map(|p| p.to_string_lossy().into_owned()),
                detail: Some("Antigravity CLI (`agy`)".to_string()),
            },
            RuntimeToolHealth {
                name: "antigravity-conversation",
                available: health.antigravity_conversation.available
                    || (session.ls_base_url.is_some() && session.csrf_token.is_some()),
                version: health.antigravity_conversation.version,
                path: None,
                detail: Some("Official Antigravity ConversationService (Active Session Env)".to_string()),
            },
        ],
        env_keys,
        profiles,
        provider_presets: default_provider_presets(),
        antigravity_project_id: binding.and_then(|b| b.antigravity_project_id.clone()),
        host_antigravity_project_id: binding
            .and_then(|b| b.host_antigravity_project_id.clone())
            .or_else(|| session.host_project_id.clone()),
        host_workspace_root: binding
            .and_then(|b| b.host_workspace_root.clone())
            .or_else(|| session.host_workspace_root.clone()),
        project_binding_status: binding.map(|b| b.status),
        project_binding_warning: binding.and_then(|b| b.warning.clone()),
    }
}

#[derive(Debug, Deserialize)]
struct CreateConnectorProfileRequest {
    name: String,
    provider: AgentProvider,
    transport: AgentTransport,
    model: Option<String>,
    effort: Option<ReasoningEffort>,
    #[serde(default)]
    roles: Vec<String>,
    mcp_server_name: Option<String>,
    custom_mcp_url: Option<String>,
    #[serde(default)]
    extra_config: Value,
    enabled: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct UpdateConnectorProfileRequest {
    name: Option<String>,
    provider: Option<AgentProvider>,
    transport: Option<AgentTransport>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    model: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    effort: Option<Option<ReasoningEffort>>,
    roles: Option<Vec<String>>,
    mcp_server_name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    custom_mcp_url: Option<Option<String>>,
    extra_config: Option<Value>,
    enabled: Option<bool>,
}

async fn list_workspace_connector_profiles(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Vec<ConnectorProfile>>> {
    let _ = state.store.get_workspace(&id).await?;
    Ok(Json(state.store.list_connector_profiles(&id).await?))
}

async fn create_workspace_connector_profile(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<CreateConnectorProfileRequest>,
) -> ApiResult<(StatusCode, Json<ConnectorProfile>)> {
    let _ = state.store.get_workspace(&id).await?;
    let now = Utc::now();
    let profile = ConnectorProfile {
        id: Uuid::new_v4().to_string(),
        workspace_id: id,
        name: req.name.trim().to_string(),
        provider: req.provider,
        transport: req.transport,
        model: req
            .model
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty()),
        effort: req.effort,
        roles: req.roles,
        mcp_server_name: req
            .mcp_server_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "lokiro".to_string()),
        custom_mcp_url: req
            .custom_mcp_url
            .map(|u| u.trim().to_string())
            .filter(|u| !u.is_empty()),
        extra_config: if req.extra_config.is_null() {
            Value::Object(Default::default())
        } else {
            req.extra_config
        },
        enabled: req.enabled.unwrap_or(true),
        created_at: now,
        updated_at: now,
    };
    let created = state.store.create_connector_profile(profile).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn update_connector_profile(
    State(state): State<AppState>,
    AxumPath(profile_id): AxumPath<String>,
    Json(req): Json<UpdateConnectorProfileRequest>,
) -> ApiResult<Json<ConnectorProfile>> {
    let updated = state
        .store
        .update_connector_profile(
            &profile_id,
            ConnectorProfilePatch {
                name: req.name,
                provider: req.provider,
                transport: req.transport,
                model: req.model,
                effort: req.effort,
                roles: req.roles,
                mcp_server_name: req.mcp_server_name,
                custom_mcp_url: req.custom_mcp_url,
                extra_config: req.extra_config,
                enabled: req.enabled,
            },
        )
        .await?;
    Ok(Json(updated))
}

async fn delete_connector_profile(
    State(state): State<AppState>,
    AxumPath(profile_id): AxumPath<String>,
) -> ApiResult<StatusCode> {
    state.store.delete_connector_profile(&profile_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize, Default)]
struct InitConnectorsRequest {
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    port: Option<u16>,
    mcp_url: Option<String>,
    mcp_server_name: Option<String>,
    provider: Option<AgentProvider>,
    transport: Option<AgentTransport>,
    model: Option<String>,
    effort: Option<ReasoningEffort>,
    #[serde(default)]
    roles: Vec<String>,
    agent_name: Option<String>,
    #[allow(dead_code)]
    include_stdio: Option<bool>,
    write: Option<bool>,
}

#[derive(Debug, Serialize)]
struct InitConnectorsResponse {
    config_path: String,
    antigravity_config_json: String,
    generic_mcp_config_json: String,
    codex_mcp_add_command: String,
    codex_launch_command: String,
    agent_bootstrap_prompt: String,
    written: bool,
}

async fn init_workspace_connectors(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    body: Option<Json<InitConnectorsRequest>>,
) -> ApiResult<Json<InitConnectorsResponse>> {
    let ws = state.store.get_workspace(&id).await?;
    let mut req = body.map(|Json(b)| b).unwrap_or_default();
    if req.workspace_id.is_none() {
        req.workspace_id = Some(id);
    }
    let port = resolve_port(req.port, req.mcp_url.as_deref(), state.http_port);
    let write = req.write.unwrap_or(true);
    execute_connectors_init(&ws.id, Path::new(&ws.root_path), port, write, &req).await
}

async fn generate_connectors(
    State(state): State<AppState>,
    body: Option<Json<InitConnectorsRequest>>,
) -> ApiResult<Json<InitConnectorsResponse>> {
    let req = body.map(|Json(b)| b).unwrap_or_default();
    let (ws_id, root) = if let Some(ws_id) = req.workspace_id.as_deref() {
        let ws = state.store.get_workspace(ws_id).await?;
        (ws.id, PathBuf::from(ws.root_path))
    } else if let Some(path) = req.workspace_path.as_deref() {
        ("default".to_string(), PathBuf::from(path))
    } else if let Some(first) = state.store.list_workspaces().await?.into_iter().next() {
        (first.id, PathBuf::from(first.root_path))
    } else {
        (
            "default".to_string(),
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        )
    };
    let port = resolve_port(req.port, req.mcp_url.as_deref(), state.http_port);
    let write = req.write.unwrap_or(true);
    execute_connectors_init(&ws_id, &root, port, write, &req).await
}

async fn execute_connectors_init(
    workspace_id: &str,
    root: &Path,
    port: u16,
    write: bool,
    req: &InitConnectorsRequest,
) -> ApiResult<Json<InitConnectorsResponse>> {
    let alias = req
        .mcp_server_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("lokiro");
    let custom_url = req
        .mcp_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty());
    let effective_url = custom_url
        .map(ToString::to_string)
        .unwrap_or_else(|| AntigravityConnector::mcp_url(port));
    let model = req.model.as_deref().map(str::trim).filter(|m| !m.is_empty());
    let provider = req.provider.unwrap_or(AgentProvider::Antigravity);
    let transport = req.transport.unwrap_or(AgentTransport::McpStreamableHttp);
    let agent_name = req
        .agent_name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .unwrap_or(alias);

    let (config_path, config_json, written) = if write && alias == "lokiro" && custom_url.is_none() {
        let written_path = AntigravityConnector::write_mcp_config(root, port).await?;
        let content = tokio::fs::read_to_string(&written_path)
            .await
            .unwrap_or_else(|_| {
                serde_json::to_string_pretty(&AntigravityConnector::render_mcp_config(port))
                    .unwrap_or_default()
            });
        (written_path, content, true)
    } else {
        let path = root.join(".agents").join("mcp_config.json");
        let rendered = AntigravityConnector::render_mcp_config_with_options(
            port,
            alias,
            custom_url,
            model,
            req.effort,
        );
        let content = serde_json::to_string_pretty(&rendered).unwrap_or_default();
        if write {
            if let Some(parent) = path.parent() {
                let _ = tokio::fs::create_dir_all(parent).await;
            }
            tokio::fs::write(&path, format!("{content}\n"))
                .await
                .map_err(|e| LokiroError::Runtime(format!("failed to write {}: {e}", path.display())))?;
            (path, content, true)
        } else {
            (path, content, false)
        }
    };

    let generic_mcp_config_json = serde_json::to_string_pretty(
        &AntigravityConnector::render_mcp_config_with_options(
            port,
            alias,
            custom_url,
            model,
            req.effort,
        ),
    )
    .unwrap_or_default();

    let codex_mcp_add_command =
        AntigravityConnector::codex_mcp_add_command_for(port, alias, custom_url);
    let codex_launch_command = AntigravityConnector::codex_launch_command(model, req.effort, None);
    let agent_bootstrap_prompt = AntigravityConnector::render_agent_bootstrap_prompt(
        workspace_id,
        agent_name,
        provider,
        transport,
        model,
        req.effort,
        &req.roles,
        &effective_url,
    );

    Ok(Json(InitConnectorsResponse {
        config_path: config_path.to_string_lossy().into_owned(),
        antigravity_config_json: config_json,
        generic_mcp_config_json,
        codex_mcp_add_command,
        codex_launch_command,
        agent_bootstrap_prompt,
        written,
    }))
}

fn resolve_port(explicit_port: Option<u16>, mcp_url: Option<&str>, fallback: u16) -> u16 {
    if let Some(p) = explicit_port {
        return p;
    }
    if let Some(url) = mcp_url
        && let Some(rest) = url.rsplit(':').next()
        && let Some(port_part) = rest.split('/').next()
        && let Ok(parsed) = port_part.parse::<u16>()
    {
        return parsed;
    }
    fallback
}

// =============================================================================
// Audit Replay
// =============================================================================

async fn list_workspace_audit(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<AuditQuery>,
) -> ApiResult<Json<Vec<AuditEvent>>> {
    let _ = state.store.get_workspace(&id).await?;
    let mut events = if q.latest.unwrap_or(false) {
        state
            .store
            .list_latest_timeline(
                &id,
                q.run_id.as_deref(),
                q.after_seq,
                q.event_type.as_deref(),
                q.limit,
            )
            .await?
    } else {
        state
            .store
            .list_timeline(
                &id,
                q.run_id.as_deref(),
                q.after_seq,
                q.event_type.as_deref(),
                q.limit,
            )
            .await?
    };
    orchestrator::enrich_audit_events(&state.store, &id, &mut events).await;
    Ok(Json(events))
}

fn parse_decision(decision: Option<&str>, approve: Option<bool>) -> ApiResult<bool> {
    if let Some(b) = approve {
        return Ok(b);
    }
    match decision.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("approved" | "approve" | "accept") => Ok(true),
        Some("rejected" | "reject" | "decline") => Ok(false),
        Some(other) => Err(LokiroError::Validation(format!(
            "invalid decision '{other}'; expected 'approved' or 'rejected'"
        ))
        .into()),
        None => Err(LokiroError::Validation("missing 'decision' field".into()).into()),
    }
}

// =============================================================================
// Telemetry & Dashboard
// =============================================================================

#[derive(Debug, Deserialize)]
struct DashboardQuery {
    range: Option<String>,
    date: Option<String>,
    provider: Option<AgentProvider>,
    run_id: Option<String>,
}

async fn get_workspace_dashboard(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<DashboardQuery>,
) -> ApiResult<Json<DashboardSnapshot>> {
    let _ = state.store.get_workspace(&id).await?;
    let tasks = state.store.list_tasks(&id, None).await?;
    let runs = state.store.list_runs(&id).await?;
    let docs = state.store.list_context_docs(&id).await?;
    let mut audit_events = state
        .store
        .list_latest_timeline(&id, q.run_id.as_deref(), Some(0), None, Some(2000))
        .await?;
    orchestrator::enrich_audit_events(&state.store, &id, &mut audit_events).await;

    // Pull exact per-turn telemetry from any Antigravity conversation transcripts linked to this workspace.
    crate::telemetry_sync::sync_workspace_antigravity_telemetry(&state.store, &id, &audit_events)
        .await;

    let records = state
        .store
        .list_llm_usage(&id, q.run_id.as_deref(), None, Some(10_000))
        .await?;

    let snapshot = build_dashboard_snapshot(
        &id,
        &records,
        &tasks,
        &runs,
        &docs,
        &audit_events,
        &DashboardQueryOptions {
            range: q.range.unwrap_or_else(|| "30d".to_string()),
            date_filter: q.date,
            provider_filter: q.provider,
            run_id_filter: q.run_id,
            now: None,
        },
    );

    Ok(Json(snapshot))
}

#[derive(Debug, Deserialize)]
struct TelemetryUsageQuery {
    run_id: Option<String>,
    task_id: Option<String>,
    limit: Option<i64>,
}

async fn list_workspace_telemetry_usage(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<TelemetryUsageQuery>,
) -> ApiResult<Json<Vec<LlmUsageRecord>>> {
    let _ = state.store.get_workspace(&id).await?;
    if let Ok(mut audit_events) = state
        .store
        .list_latest_timeline(&id, q.run_id.as_deref(), Some(0), None, Some(2000))
        .await
    {
        orchestrator::enrich_audit_events(&state.store, &id, &mut audit_events).await;
        crate::telemetry_sync::sync_workspace_antigravity_telemetry(&state.store, &id, &audit_events)
            .await;
    }
    let rows = state
        .store
        .list_llm_usage(&id, q.run_id.as_deref(), q.task_id.as_deref(), q.limit)
        .await?;
    Ok(Json(rows))
}

#[derive(Debug, Deserialize)]
struct RecordTelemetryUsageRequest {
    run_id: Option<String>,
    task_id: Option<String>,
    step_id: Option<String>,
    agent_id: Option<String>,
    provider: Option<AgentProvider>,
    transport: Option<AgentTransport>,
    model: String,
    phase: Option<String>,
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    cache_read_tokens: u64,
    #[serde(default)]
    cache_write_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    thinking_tokens: u64,
    context_window: Option<u64>,
    context_used_tokens: Option<u64>,
    ttft_ms: Option<u64>,
    streaming_ms: Option<u64>,
    #[serde(default)]
    duration_ms: u64,
    #[serde(default)]
    tool_calls_count: u64,
    #[serde(default)]
    tool_exec_ms: u64,
    cost_usd: Option<f64>,
    cache_savings_usd: Option<f64>,
    #[serde(default)]
    estimated: bool,
    metadata: Option<Value>,
    created_at: Option<DateTime<Utc>>,
}

async fn record_workspace_telemetry_usage(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<RecordTelemetryUsageRequest>,
) -> ApiResult<(StatusCode, Json<LlmUsageRecord>)> {
    let _ = state.store.get_workspace(&id).await?;
    if req.model.trim().is_empty() {
        return Err(LokiroError::Validation("telemetry 'model' must not be empty".into()).into());
    }
    let record = LlmUsageRecord {
        id: Uuid::new_v4().to_string(),
        workspace_id: id,
        run_id: req.run_id,
        task_id: req.task_id,
        step_id: req.step_id,
        agent_id: req.agent_id,
        provider: req.provider.unwrap_or(AgentProvider::Custom),
        transport: req.transport.unwrap_or(AgentTransport::McpStreamableHttp),
        model: req.model.trim().to_string(),
        phase: req.phase.unwrap_or_else(|| "executing".to_string()),
        input_tokens: req.input_tokens,
        cache_read_tokens: req.cache_read_tokens,
        cache_write_tokens: req.cache_write_tokens,
        output_tokens: req.output_tokens,
        thinking_tokens: req.thinking_tokens,
        context_window: req.context_window,
        context_used_tokens: req.context_used_tokens,
        ttft_ms: req.ttft_ms,
        streaming_ms: req.streaming_ms,
        duration_ms: req.duration_ms,
        tool_calls_count: req.tool_calls_count,
        tool_exec_ms: req.tool_exec_ms,
        cost_usd: req.cost_usd,
        cache_savings_usd: req.cache_savings_usd,
        estimated: req.estimated,
        metadata: req.metadata.unwrap_or_else(|| json!({})),
        created_at: req.created_at.unwrap_or_else(Utc::now),
    };
    let saved = state.store.record_llm_usage(record).await?;
    Ok((StatusCode::CREATED, Json(saved)))
}
