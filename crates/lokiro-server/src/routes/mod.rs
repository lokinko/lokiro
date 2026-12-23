//! Axum REST API handlers (`/health`, `/api/v1/*`) matching Spec 04 and `web/src/api/client.ts`.

pub(super) use std::collections::{BTreeMap, HashMap};
pub(super) use std::path::{Path, PathBuf};

pub(super) use axum::extract::{Path as AxumPath, Query, State};
pub(super) use axum::http::StatusCode;
pub(super) use axum::response::{IntoResponse, Response};
pub(super) use axum::routing::{delete, get, post};
pub(super) use axum::{Json, Router};
pub(super) use chrono::{DateTime, Utc};
pub(super) use serde::{Deserialize, Deserializer, Serialize};
pub(super) use serde_json::{Value, json};
pub(super) use uuid::Uuid;

pub(super) use lokiro_core::{
    AgentInfo, AgentProvider, AgentTransport, AntigravityProjectDescriptor, ApprovalPolicy, ApprovalRequest, ApprovalStatus, AuditEvent, CompileOptions, CompiledPlan, CompilerDiagnostic,
    ConnectorProfile, ContextPatchProposal, DashboardQueryOptions, DashboardSnapshot, DiagnosticSeverity, DiscoveryPolicy, DiscussionChannel, DiscussionMessage, EdgeKind, FileLease,
    IsolationMode, LlmUsageRecord, LokiroError, MAX_CHILDREN_PER_PARENT, MasterContextDoc, MasterContextRevision, PatchStatus, ReasoningEffort, RunMode, RunStatus, RunStep, SenderType,
    TaskAuthorType, TaskEdge, TaskNode, TaskStatus, TodoItemWithWorkspace, TodoWorkspaceBinding, WorkflowRun, Workspace, WorkspaceAntigravityBinding,
    WorkspaceProjectBindingStatus, build_dashboard_snapshot, compile_workflow_with_docs,
};
pub(super) use lokiro_core::model::TodoScheduleKind;
pub(super) use lokiro_core::todo::{TodoItem, TodoPriority, TodoStatus};
pub(super) use lokiro_runtime::{
    ANTIGRAVITY_STANDALONE_PROJECT_ID, ANTIGRAVITY_SUPPORTED_EFFORTS, AntigravityConnector,
    DEFAULT_CODEX_API_MODEL, DEFAULT_GEMINI_MODEL, antigravity_tier_for_effort, detect_local_runtimes, is_standalone_antigravity_project_id,
};
pub(super) use lokiro_store::repo::WorkspaceSummary;
pub(super) use lokiro_store::{ ConnectorProfilePatch, RunDispatchMode, RunRuntimeState, TaskUpdatePatch, TodoListFilter, TodoUpdatePatch, WorkspaceUpdatePatch, WorktreeMergeConflictRecord };

pub(super) use crate::orchestrator;
pub(super) use crate::state::{AppState, ExecutionMode, OrchestratorCommand, OrchestratorModelOverride};
pub(super) use crate::workspace_path::{
    default_workspace_name_from_path, evaluate_workspace_antigravity_binding, find_workspace_by_path_key, host_antigravity_project_id, normalize_antigravity_project_id, normalize_antigravity_project_path,
    resolve_host_workspace_root, resolve_local_workspace_root_path, resolve_or_create_workspace_in_store, workspace_path_key,
};

mod collab_context;
mod connectors;
pub mod fs;
mod schedules;
mod tasks_runs;
mod todos;
mod workspaces;
mod worktrees;

use collab_context::*;
use connectors::*;
use fs::*;
use schedules::*;
use tasks_runs::*;
use todos::*;
use workspaces::*;
use worktrees::*;

pub use connectors::{AntigravityModelsResponse, ProviderModelOption, ProviderModelPreset};
pub(crate) use workspaces::{AntigravitySessionInfo, resolve_antigravity_session_info};

async fn sync_and_enrich_workspace_audit(state: &AppState, workspace_id: &str, run_id: Option<&str>) -> ApiResult<Vec<AuditEvent>> {
    let mut events = state.store.list_latest_timeline(workspace_id, run_id, Some(0), None, Some(2000)).await?;
    orchestrator::enrich_audit_events(&state.store, workspace_id, &mut events).await;
    crate::telemetry_sync::sync_workspace_antigravity_telemetry(&state.store, workspace_id, &events).await;
    Ok(events)
}

/// Registers all `/health` and `/api/v1/*` routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/health", get(health))
        .route("/api/v1/fs/directories", get(list_directories))
        .route("/api/v1/fs/pick-directory", post(pick_directory))
        .route("/api/v1/workspaces", get(list_workspaces).post(create_workspace))
        .route("/api/v1/workspaces/resolve", post(resolve_workspace))
        .route("/api/v1/workspaces/summaries", get(list_workspace_summaries))
        .route("/api/v1/workspaces/{id}", get(get_workspace).patch(update_workspace))
        .route("/api/v1/workspaces/{id}/antigravity-project/resolve", post(resolve_workspace_antigravity_project))
        .route("/api/v1/antigravity/projects", get(list_antigravity_projects))
        .route("/api/v1/antigravity/models", get(get_antigravity_models))
        .route("/api/v1/workspaces/{id}/context", get(get_workspace_context))
        .route("/api/v1/workspaces/{id}/context/arch-map", get(get_workspace_arch_map))
        .route("/api/v1/workspaces/{id}/context/docs", post(create_context_doc))
        .route("/api/v1/context/docs/{doc_id}", get(get_context_doc).put(update_context_doc))
        .route("/api/v1/context/docs/{doc_id}/revisions", get(list_context_revisions))
        .route("/api/v1/workspaces/{id}/context/proposals", get(list_context_proposals).post(propose_context_patch))
        .route("/api/v1/context/proposals/{proposal_id}/resolve", post(resolve_context_proposal))
        .route("/api/v1/workspaces/{id}/tasks", get(list_tasks).post(create_task))
        .route("/api/v1/workspaces/{id}/schedules", get(list_workspace_schedules))
        .route("/api/v1/workspaces/{id}/tasks/generate-title", post(generate_task_title))
        .route("/api/v1/tasks/by-path", post(create_task_by_path))
        .route("/api/v1/tasks/{task_id}", get(get_task).patch(update_task).delete(delete_task))
        .route("/api/v1/tasks/{task_id}/schedule", get(get_task_schedule_handler).put(upsert_task_schedule_handler).delete(delete_task_schedule_handler))
        .route("/api/v1/tasks/{task_id}/schedule/trigger", post(trigger_task_schedule_handler))
        .route("/api/v1/schedules/validate", post(validate_schedule_handler))
        .route("/api/v1/tasks/{task_id}/context-packet", get(get_task_context_packet))
        .route("/api/v1/tasks/{parent_task_id}/subtasks", post(create_subtask))
        .route("/api/v1/tasks/{task_id}/decompose", post(decompose_task))
        .route("/api/v1/workspaces/{id}/tasks/decompose-batch", post(decompose_tasks_batch))
        .route("/api/v1/workspaces/{id}/edges", get(list_edges).post(create_edge))
        .route("/api/v1/edges/{edge_id}", delete(delete_edge))
        .route("/api/v1/workspaces/{id}/compile", post(compile_workspace))
        .route("/api/v1/workspaces/{id}/runs", get(list_runs).post(start_run))
        .route("/api/v1/runs/{run_id}", get(get_run_detail))
        .route("/api/v1/runs/{run_id}/mode", axum::routing::patch(update_run_mode))
        .route("/api/v1/runs/{run_id}/execution-mode", axum::routing::patch(update_run_execution_mode))
        .route("/api/v1/runs/{run_id}/pause", post(pause_run))
        .route("/api/v1/runs/{run_id}/resume", post(resume_run))
        .route("/api/v1/runs/{run_id}/cancel", post(cancel_run))
        .route("/api/v1/runs/{run_id}/dispatch-mock", post(dispatch_mock_run))
        .route("/api/v1/runs/{run_id}/dispatch-live", post(dispatch_live_run))
        .route("/api/v1/runs/{run_id}/recover", post(recover_run))
        .route("/api/v1/runs/{run_id}/timeline", get(get_run_timeline))
        .route("/api/v1/runs/{run_id}/channels", get(get_run_channels))
        .route("/api/v1/workspaces/{id}/worktrees", get(list_workspace_worktrees))
        .route("/api/v1/workspaces/{id}/worktrees/prune", post(prune_workspace_worktrees))
        .route("/api/v1/workspaces/{id}/worktree-conflicts", get(list_worktree_conflicts))
        .route("/api/v1/worktree-conflicts/{conflict_id}/retry", post(retry_worktree_conflict))
        .route("/api/v1/workspaces/{id}/channels", get(list_workspace_channels))
        .route("/api/v1/channels/{channel_id}/messages", get(list_channel_messages).post(post_channel_message))
        .route("/api/v1/workspaces/{id}/approvals", get(list_workspace_approvals))
        .route("/api/v1/workspaces/{id}/approvals/summarize-pending", post(summarize_pending_approvals))
        .route("/api/v1/approvals", get(list_all_approvals))
        .route("/api/v1/approvals/{approval_id}/resolve", post(resolve_approval))
        .route("/api/v1/approvals/{approval_id}/summarize", post(summarize_approval))
        .route("/api/v1/approvals/{approval_id}/summary", post(submit_approval_summary))
        .route("/api/v1/workspaces/{id}/agents", get(list_workspace_agents))
        .route("/api/v1/agents", get(list_all_agents))
        .route("/api/v1/workspaces/{id}/leases", get(list_workspace_leases))
        .route("/api/v1/leases", get(list_all_leases))
        .route("/api/v1/leases/{lease_id}", delete(release_lease))
        .route("/api/v1/workspaces/{id}/connectors/status", get(get_workspace_connectors_status))
        .route("/api/v1/workspaces/{id}/connectors/init", post(init_workspace_connectors))
        .route("/api/v1/workspaces/{id}/connectors/profiles", get(list_workspace_connector_profiles).post(create_workspace_connector_profile))
        .route("/api/v1/connectors/profiles/{profile_id}", axum::routing::patch(update_connector_profile).delete(delete_connector_profile))
        .route("/api/v1/connectors/status", get(get_global_connectors_status))
        .route("/api/v1/connectors/generate", post(generate_connectors))
        .route("/api/v1/workspaces/{id}/audit", get(list_workspace_audit))
        .route("/api/v1/workspaces/{id}/dashboard", get(get_workspace_dashboard))
        .route("/api/v1/workspaces/{id}/telemetry/usage", get(list_workspace_telemetry_usage).post(record_workspace_telemetry_usage))
        .route("/api/v1/todos", get(list_todos).post(create_todo))
        .route("/api/v1/todos/{todo_id}", get(get_todo).patch(update_todo).delete(delete_todo))
        .route("/api/v1/todos/{todo_id}/bind-workspace", post(bind_todo_workspace))
        .route("/api/v1/todos/{todo_id}/execute", post(execute_todo))
        .route("/api/v1/todos/{todo_id}/run", post(run_todo))
        .route("/api/v1/todos/{todo_id}/cancel", post(cancel_todo))
        .route("/api/v1/workspaces/{id}/todos", get(list_workspace_todos).post(create_workspace_todo))
}

// =============================================================================
// Error Handling
// =============================================================================

#[derive(Debug)]
pub struct ApiError(pub LokiroError);

impl From<LokiroError> for ApiError { fn from(err: LokiroError) -> Self { Self(err) } }

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code) = match &self.0 {
            LokiroError::NotFound(_) => (StatusCode::NOT_FOUND, "NOT_FOUND"), LokiroError::Conflict(_) => (StatusCode::CONFLICT, "CONFLICT"),
            LokiroError::Validation(_) => (StatusCode::BAD_REQUEST, "VALIDATION_ERROR"), LokiroError::CycleDetected(_) => (StatusCode::UNPROCESSABLE_ENTITY, "CYCLE_DETECTED"),
            LokiroError::LeaseDenied(_) => (StatusCode::LOCKED, "LEASE_DENIED"), LokiroError::PolicyViolation(_) => (StatusCode::FORBIDDEN, "POLICY_VIOLATION"),
            LokiroError::ApprovalRequired(_) => (StatusCode::CONFLICT, "APPROVAL_REQUIRED"), LokiroError::Storage(_) => (StatusCode::INTERNAL_SERVER_ERROR, "STORAGE_ERROR"),
            LokiroError::Runtime(_) => (StatusCode::INTERNAL_SERVER_ERROR, "RUNTIME_ERROR"), LokiroError::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR"),
        };

        let body = json!({ "error": self.0.to_string(), "code": code });
        (status, Json(body)).into_response()
    }
}

pub(super) type ApiResult<T> = Result<T, ApiError>;

pub(super) fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>, D: Deserializer<'de>,
{ Deserialize::deserialize(deserializer).map(Some) }

pub(super) const fn default_true() -> bool { true }

// =============================================================================
// Health
// =============================================================================

#[derive(Debug, Serialize)]
pub(super) struct HealthResponse { status: &'static str, sqlite_wal: bool, version: &'static str }

pub(super) async fn health(State(state): State<AppState>) -> ApiResult<Json<HealthResponse>> {
    // Verify SQLite connectivity by executing a lightweight read query.
    let _ = state.store.list_workspaces().await?;
    Ok(Json(HealthResponse { status: "ok", sqlite_wal: !state.store.pool().is_closed(), version: env!("CARGO_PKG_VERSION") }))
}

// =============================================================================
// Audit Replay
// =============================================================================

#[derive(Debug, Deserialize)]
pub(super) struct AuditQuery {
    pub(super) run_id: Option<String>,
    pub(super) after_seq: Option<i64>,
    pub(super) limit: Option<usize>,
    pub(super) event_type: Option<String>,
    pub(super) latest: Option<bool>,
}

async fn query_enriched_timeline(state: &AppState, workspace_id: &str, run_id: Option<&str>, q: &AuditQuery) -> ApiResult<Vec<AuditEvent>> {
    let mut events = if q.latest.unwrap_or(false) {
        state.store.list_latest_timeline(workspace_id, run_id, q.after_seq, q.event_type.as_deref(), q.limit).await?
    } else { state.store.list_timeline(workspace_id, run_id, q.after_seq, q.event_type.as_deref(), q.limit).await? };
    orchestrator::enrich_audit_events(&state.store, workspace_id, &mut events).await;
    Ok(events)
}

async fn list_workspace_audit(State(state): State<AppState>, AxumPath(id): AxumPath<String>, Query(q): Query<AuditQuery>) -> ApiResult<Json<Vec<AuditEvent>>> {
    let _ = state.store.get_workspace(&id).await?;
    Ok(Json(query_enriched_timeline(&state, &id, q.run_id.as_deref(), &q).await?))
}

pub(super) fn parse_decision(decision: Option<&str>, approve: Option<bool>) -> ApiResult<bool> {
    if let Some(b) = approve { return Ok(b); }
    match decision.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("approved" | "approve" | "accept") => Ok(true), Some("rejected" | "reject" | "decline") => Ok(false),
        Some(other) => Err(LokiroError::Validation(format!("invalid decision '{other}'; expected 'approved' or 'rejected'")).into()), None => Err(LokiroError::Validation("missing 'decision' field".into()).into()),
    }
}

// =============================================================================
// Telemetry & Dashboard
// =============================================================================

#[derive(Debug, Deserialize)]
pub(super) struct DashboardQuery { range: Option<String>, date: Option<String>, provider: Option<AgentProvider>, run_id: Option<String> }

pub(super) async fn get_workspace_dashboard(State(state): State<AppState>, AxumPath(id): AxumPath<String>, Query(q): Query<DashboardQuery>) -> ApiResult<Json<DashboardSnapshot>> {
    let _ = state.store.get_workspace(&id).await?;
    let (tasks, runs, docs, audit_events) = tokio::try_join!(
        async { state.store.list_tasks(&id, None).await.map_err(ApiError::from) },
        async { state.store.list_runs(&id).await.map_err(ApiError::from) },
        async { state.store.list_context_docs(&id).await.map_err(ApiError::from) },
        sync_and_enrich_workspace_audit(&state, &id, q.run_id.as_deref()),
    )?;

    let records = state.store.list_llm_usage(&id, q.run_id.as_deref(), None, Some(10_000)).await?;

    let snapshot = build_dashboard_snapshot(
        &id, &records, &tasks, &runs, &docs, &audit_events, &DashboardQueryOptions { range: q.range.unwrap_or_else(|| "30d".to_string()), date_filter: q.date, provider_filter: q.provider, run_id_filter: q.run_id, now: None },
    );

    Ok(Json(snapshot))
}

#[derive(Debug, Deserialize)]
pub(super) struct TelemetryUsageQuery { run_id: Option<String>, task_id: Option<String>, limit: Option<i64> }

pub(super) async fn list_workspace_telemetry_usage(
    State(state): State<AppState>, AxumPath(id): AxumPath<String>, Query(q): Query<TelemetryUsageQuery>,
) -> ApiResult<Json<Vec<LlmUsageRecord>>> {
    let _ = state.store.get_workspace(&id).await?;
    let _ = sync_and_enrich_workspace_audit(&state, &id, q.run_id.as_deref()).await;
    let rows = state.store.list_llm_usage(&id, q.run_id.as_deref(), q.task_id.as_deref(), q.limit).await?;
    Ok(Json(rows))
}

#[derive(Debug, Deserialize)]
pub(super) struct RecordTelemetryUsageRequest {
    run_id: Option<String>, task_id: Option<String>, step_id: Option<String>, agent_id: Option<String>, provider: Option<AgentProvider>, transport: Option<AgentTransport>, model: String, phase: Option<String>,
    #[serde(default)] input_tokens: u64,
    #[serde(default)] cache_read_tokens: u64,
    #[serde(default)] cache_write_tokens: u64,
    #[serde(default)] output_tokens: u64,
    #[serde(default)] thinking_tokens: u64,
    context_window: Option<u64>, context_used_tokens: Option<u64>, ttft_ms: Option<u64>, streaming_ms: Option<u64>,
    #[serde(default)] duration_ms: u64,
    #[serde(default)] tool_calls_count: u64,
    #[serde(default)] tool_exec_ms: u64,
    cost_usd: Option<f64>, cache_savings_usd: Option<f64>,
    #[serde(default)] estimated: bool,
    metadata: Option<Value>, created_at: Option<DateTime<Utc>>,
}

pub(super) async fn record_workspace_telemetry_usage(
    State(state): State<AppState>, AxumPath(id): AxumPath<String>, Json(req): Json<RecordTelemetryUsageRequest>,
) -> ApiResult<(StatusCode, Json<LlmUsageRecord>)> {
    let _ = state.store.get_workspace(&id).await?;
    if req.model.trim().is_empty() { return Err(LokiroError::Validation("telemetry 'model' must not be empty".into()).into()); }
    let record = LlmUsageRecord {
        id: Uuid::new_v4().to_string(), workspace_id: id, run_id: req.run_id, task_id: req.task_id, step_id: req.step_id, agent_id: req.agent_id,
        provider: req.provider.unwrap_or(AgentProvider::Custom), transport: req.transport.unwrap_or(AgentTransport::McpStreamableHttp), model: req.model.trim().to_string(),
        phase: req.phase.unwrap_or_else(|| "executing".to_string()), input_tokens: req.input_tokens, cache_read_tokens: req.cache_read_tokens,
        cache_write_tokens: req.cache_write_tokens, output_tokens: req.output_tokens, thinking_tokens: req.thinking_tokens, context_window: req.context_window,
        context_used_tokens: req.context_used_tokens, ttft_ms: req.ttft_ms, streaming_ms: req.streaming_ms, duration_ms: req.duration_ms,
        tool_calls_count: req.tool_calls_count, tool_exec_ms: req.tool_exec_ms, cost_usd: req.cost_usd, cache_savings_usd: req.cache_savings_usd, estimated: req.estimated,
        metadata: req.metadata.unwrap_or_else(|| json!({})), created_at: req.created_at.unwrap_or_else(Utc::now),
    };
    let saved = state.store.record_llm_usage(record).await?;
    Ok((StatusCode::CREATED, Json(saved)))
}
