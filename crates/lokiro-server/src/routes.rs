//! Axum REST API handlers (`/health`, `/api/v1/*`) matching Spec 04 and `web/src/api/client.ts`.

use std::collections::HashMap;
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
    AgentInfo, AgentProvider, ApprovalPolicy, ApprovalRequest, ApprovalStatus, AuditEvent,
    CompileOptions, CompiledPlan, ContextPatchProposal, DiscoveryPolicy, DiscussionChannel,
    DiscussionMessage, EdgeKind, FileLease, IsolationMode, LokiroError, MasterContextDoc,
    MasterContextRevision, PatchStatus, RunStatus, RunStep, SenderType, TaskEdge, TaskNode,
    TaskStatus, UnmetUpstreamStrategy, WorkflowRun, Workspace, compile_workflow_with_docs,
};
use lokiro_runtime::{AntigravityConnector, detect_local_runtimes};
use lokiro_store::TaskUpdatePatch;

use crate::orchestrator;
use crate::state::{AppState, OrchestratorCommand};

/// Registers all `/health` and `/api/v1/*` routes.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/health", get(health))
        // Workspaces
        .route("/api/v1/workspaces", get(list_workspaces).post(create_workspace))
        .route("/api/v1/workspaces/{id}", get(get_workspace))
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
            "/api/v1/tasks/{task_id}",
            get(get_task).patch(update_task).delete(delete_task),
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
        .route("/api/v1/runs/{run_id}/timeline", get(get_run_timeline))
        .route("/api/v1/runs/{run_id}/channels", get(get_run_channels))
        // Bounded Discussions
        .route("/api/v1/workspaces/{id}/channels", get(list_workspace_channels))
        .route(
            "/api/v1/channels/{channel_id}/messages",
            get(list_channel_messages).post(post_channel_message),
        )
        // Approvals
        .route("/api/v1/workspaces/{id}/approvals", get(list_workspace_approvals))
        .route("/api/v1/approvals", get(list_all_approvals))
        .route(
            "/api/v1/approvals/{approval_id}/resolve",
            post(resolve_approval),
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
        .route("/api/v1/connectors/status", get(get_global_connectors_status))
        .route("/api/v1/connectors/generate", post(generate_connectors))
        // Audit Replay
        .route("/api/v1/workspaces/{id}/audit", get(list_workspace_audit))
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
// Workspaces
// =============================================================================

#[derive(Debug, Deserialize)]
struct CreateWorkspaceRequest {
    name: String,
    root_path: String,
    description: Option<String>,
    default_isolation: Option<IsolationMode>,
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
    let now = Utc::now();
    let ws = Workspace {
        id: Uuid::new_v4().to_string(),
        name: req.name.trim().to_string(),
        root_path: req.root_path.trim().to_string(),
        description: req.description,
        default_isolation: req.default_isolation.unwrap_or_default(),
        created_at: now,
        updated_at: now,
    };
    let created = state.store.create_workspace(ws).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn get_workspace(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Workspace>> {
    Ok(Json(state.store.get_workspace(&id).await?))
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
}

async fn create_task(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<CreateTaskRequest>,
) -> ApiResult<(StatusCode, Json<TaskNode>)> {
    let ws = state.store.get_workspace(&id).await?;
    if req.title.trim().is_empty() {
        return Err(LokiroError::Validation("task title must not be empty".into()).into());
    }
    let status = req.status.unwrap_or(TaskStatus::Backlog);
    let now = Utc::now();
    let task = TaskNode {
        id: Uuid::new_v4().to_string(),
        workspace_id: id,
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
    let created = state.store.create_task(task).await?;
    Ok((StatusCode::CREATED, Json(created)))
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
    Ok(Json(state.store.update_task(&task_id, patch).await?))
}

async fn delete_task(
    State(state): State<AppState>,
    AxumPath(task_id): AxumPath<String>,
) -> ApiResult<StatusCode> {
    state.store.delete_task(&task_id).await?;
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
    let _ = state.store.get_workspace(&id).await?;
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

    let plan = compile_workflow_with_docs(&tasks, &edges, &docs, &options.entry_task_ids, &options)?;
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
    #[serde(default)]
    unmet_upstream_strategy: UnmetUpstreamStrategy,
    max_parallel_per_wave: Option<usize>,
    #[serde(default = "default_true")]
    include_pinned_context: bool,
    triggered_by: Option<String>,
    #[serde(default)]
    dispatch_mock_agents: bool,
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
    let tasks = state.store.list_tasks(&id, None).await?;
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
        unmet_upstream_strategy: req.unmet_upstream_strategy,
        max_parallel_per_wave: req.max_parallel_per_wave,
        include_pinned_context: req.include_pinned_context,
    };
    let plan = compile_workflow_with_docs(&tasks, &edges, &docs, &req.entry_task_ids, &options)?;

    let triggered_by = req.triggered_by.as_deref().unwrap_or("human_director");
    let (run, steps, _) = state.store.start_run(&id, plan, triggered_by).await?;

    if req.dispatch_mock_agents {
        let _ = state
            .orchestrator_tx
            .send(OrchestratorCommand::DispatchMock {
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

#[derive(Debug, Deserialize)]
struct AuditQuery {
    run_id: Option<String>,
    after_seq: Option<i64>,
    limit: Option<usize>,
    event_type: Option<String>,
}

async fn get_run_timeline(
    State(state): State<AppState>,
    AxumPath(run_id): AxumPath<String>,
    Query(q): Query<AuditQuery>,
) -> ApiResult<Json<Vec<AuditEvent>>> {
    let run = state.store.get_run(&run_id).await?;
    let events = state
        .store
        .list_timeline(
            &run.workspace_id,
            Some(&run_id),
            q.after_seq,
            q.event_type.as_deref(),
            q.limit,
        )
        .await?;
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
    out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Ok(Json(out))
}

#[derive(Debug, Deserialize)]
struct ResolveApprovalRequest {
    decision: Option<String>,
    approve: Option<bool>,
    decided_by: Option<String>,
    decision_note: Option<String>,
    human_note: Option<String>,
}

async fn resolve_approval(
    State(state): State<AppState>,
    AxumPath(approval_id): AxumPath<String>,
    Json(req): Json<ResolveApprovalRequest>,
) -> ApiResult<Json<ApprovalRequest>> {
    let approve = parse_decision(req.decision.as_deref(), req.approve)?;
    let decided_by = req.decided_by.as_deref().unwrap_or("human_director");
    let note = req.decision_note.as_deref().or(req.human_note.as_deref());

    let updated = state
        .store
        .resolve_approval(&approval_id, approve, decided_by, note)
        .await?;

    // Immediately wake any waiting runtime adapter oneshot channel and notify orchestrator.
    state.relay_runtime_approval(&approval_id, approve).await;
    let _ = state
        .orchestrator_tx
        .send(OrchestratorCommand::ApprovalResolved {
            approval_id,
            approved: approve,
        })
        .await;

    Ok(Json(updated))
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

#[derive(Debug, Serialize)]
struct ConnectorsStatusResponse {
    mcp_http_url: String,
    antigravity_config_path: Option<String>,
    antigravity_configured: bool,
    antigravity_config_json: String,
    codex_mcp_add_command: String,
    runtimes: Vec<RuntimeToolHealth>,
    env_keys: HashMap<String, bool>,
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
    Ok(Json(
        build_connectors_status(Path::new(&ws.root_path), state.http_port).await,
    ))
}

async fn get_global_connectors_status(
    State(state): State<AppState>,
    Query(q): Query<ConnectorsStatusQuery>,
) -> ApiResult<Json<ConnectorsStatusResponse>> {
    let root = if let Some(ws_id) = q.workspace_id {
        PathBuf::from(state.store.get_workspace(&ws_id).await?.root_path)
    } else if let Some(path) = q.workspace_path {
        PathBuf::from(path)
    } else if let Some(first) = state.store.list_workspaces().await?.into_iter().next() {
        PathBuf::from(first.root_path)
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    };
    Ok(Json(build_connectors_status(&root, state.http_port).await))
}

async fn build_connectors_status(root_path: &Path, port: u16) -> ConnectorsStatusResponse {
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
                detail: Some("Antigravity CLI / IDE MCP Connector".to_string()),
            },
        ],
        env_keys,
    }
}

#[derive(Debug, Deserialize, Default)]
struct InitConnectorsRequest {
    workspace_id: Option<String>,
    workspace_path: Option<String>,
    port: Option<u16>,
    mcp_url: Option<String>,
    #[allow(dead_code)]
    include_stdio: Option<bool>,
    write: Option<bool>,
}

#[derive(Debug, Serialize)]
struct InitConnectorsResponse {
    config_path: String,
    antigravity_config_json: String,
    codex_mcp_add_command: String,
    written: bool,
}

async fn init_workspace_connectors(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    body: Option<Json<InitConnectorsRequest>>,
) -> ApiResult<Json<InitConnectorsResponse>> {
    let ws = state.store.get_workspace(&id).await?;
    let req = body.map(|Json(b)| b).unwrap_or_default();
    let port = resolve_port(req.port, req.mcp_url.as_deref(), state.http_port);
    let write = req.write.unwrap_or(true);
    execute_connectors_init(Path::new(&ws.root_path), port, write).await
}

async fn generate_connectors(
    State(state): State<AppState>,
    body: Option<Json<InitConnectorsRequest>>,
) -> ApiResult<Json<InitConnectorsResponse>> {
    let req = body.map(|Json(b)| b).unwrap_or_default();
    let root = if let Some(ws_id) = req.workspace_id {
        PathBuf::from(state.store.get_workspace(&ws_id).await?.root_path)
    } else if let Some(path) = req.workspace_path {
        PathBuf::from(path)
    } else if let Some(first) = state.store.list_workspaces().await?.into_iter().next() {
        PathBuf::from(first.root_path)
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    };
    let port = resolve_port(req.port, req.mcp_url.as_deref(), state.http_port);
    let write = req.write.unwrap_or(true);
    execute_connectors_init(&root, port, write).await
}

async fn execute_connectors_init(
    root: &Path,
    port: u16,
    write: bool,
) -> ApiResult<Json<InitConnectorsResponse>> {
    let (config_path, config_json, written) = if write {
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
        let content = serde_json::to_string_pretty(&AntigravityConnector::render_mcp_config(port))
            .unwrap_or_default();
        (path, content, false)
    };

    Ok(Json(InitConnectorsResponse {
        config_path: config_path.to_string_lossy().into_owned(),
        antigravity_config_json: config_json,
        codex_mcp_add_command: AntigravityConnector::codex_mcp_add_command(port),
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
    Ok(Json(
        state
            .store
            .list_timeline(
                &id,
                q.run_id.as_deref(),
                q.after_seq,
                q.event_type.as_deref(),
                q.limit,
            )
            .await?,
    ))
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
