use super::*;

// =============================================================================
// Tasks & DAG Edges
// =============================================================================

#[derive(Debug, Deserialize)]
pub(super) struct TaskFilterQuery { status: Option<TaskStatus> }

pub(super) async fn list_tasks(State(state): State<AppState>, AxumPath(id): AxumPath<String>, Query(q): Query<TaskFilterQuery>) -> ApiResult<Json<Vec<TaskNode>>> {
    let _ = state.store.get_workspace(&id).await?;
    Ok(Json(state.store.list_tasks(&id, q.status).await?))
}

#[derive(Debug, Deserialize)]
pub(super) struct CreateTaskRequest {
    title: String,
    #[serde(default)] description: String,
    status: Option<TaskStatus>, priority: Option<i32>, priority_level: Option<String>, isolation_mode: Option<IsolationMode>, approval_policy: Option<ApprovalPolicy>, discovery_policy: Option<DiscoveryPolicy>,
    #[serde(default)] write_scope: Vec<String>,
    #[serde(default)] read_scope: Vec<String>,
    #[serde(default)] context_doc_ids: Vec<String>,
    assigned_agent_id: Option<String>, preferred_provider: Option<AgentProvider>, kanban_column: Option<String>, position_x: Option<f64>, position_y: Option<f64>,
    metadata: Option<Value>, created_by_type: Option<TaskAuthorType>, created_by_id: Option<String>, parent_task_id: Option<String>,
}

pub(super) async fn create_task_in_workspace(state: &AppState, ws: &Workspace, req: CreateTaskRequest) -> ApiResult<TaskNode> {
    if req.title.trim().is_empty() { return Err(LokiroError::Validation("task title must not be empty".into()).into()); }
    let (priority, metadata) = orchestrator::resolve_create_task_priority(
        req.priority,
        req.priority_level.as_deref(),
        req.metadata,
    )?;
    let status = req.status.unwrap_or(TaskStatus::Backlog);
    let created_by_type = req.created_by_type.unwrap_or(TaskAuthorType::Human);
    let created_by_id = req.created_by_id.unwrap_or_else(|| { if created_by_type == TaskAuthorType::Human { "human_director".to_string() } else { "agent_worker".to_string() } });
    let now = Utc::now();
    let task = TaskNode {
        id: Uuid::new_v4().to_string(), workspace_id: ws.id.clone(), title: req.title, description: req.description, status, priority,
        isolation_mode: req.isolation_mode.unwrap_or(ws.default_isolation), approval_policy: req.approval_policy.unwrap_or_default(),
        discovery_policy: req.discovery_policy.unwrap_or_default(), write_scope: req.write_scope, read_scope: req.read_scope, context_doc_ids: req.context_doc_ids,
        assigned_agent_id: req.assigned_agent_id, preferred_provider: req.preferred_provider, created_by_type, created_by_id, parent_task_id: req.parent_task_id,
        kanban_column: req.kanban_column.unwrap_or_else(|| status.as_str().to_string()), position_x: req.position_x.unwrap_or(0.0), position_y: req.position_y.unwrap_or(0.0),
        version: 1, metadata, created_at: now, updated_at: now,
    };
    Ok(state.store.create_task(task).await?)
}

pub(super) async fn create_task(State(state): State<AppState>, AxumPath(id): AxumPath<String>, Json(req): Json<CreateTaskRequest>) -> ApiResult<(StatusCode, Json<TaskNode>)> {
    let ws = state.store.get_workspace(&id).await?;
    let created = create_task_in_workspace(&state, &ws, req).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

pub(super) async fn create_task_by_path(State(state): State<AppState>, Json(req): Json<CreateTaskByPathRequest>) -> ApiResult<(StatusCode, Json<CreateTaskByPathResponse>)> {
    if req.working_path.trim().is_empty() { return Err(LokiroError::Validation("working_path must not be empty".into()).into()); }
    if req.task.title.trim().is_empty() { return Err(LokiroError::Validation("task title must not be empty".into()).into()); }
    let (workspace, workspace_created, normalized_root_path) =
        resolve_or_create_workspace_in_store(&state.store, &req.working_path, req.workspace_name.as_deref(), req.workspace_description.as_deref(), req.default_isolation, req.default_run_mode, req.antigravity_project_id.as_deref()).await?;
    if let Some(mode) = req.default_execution_mode {
        orchestrator::persist_workspace_execution_mode(&state, &workspace.id, mode, Some("human_director")).await;
    }
    let task = create_task_in_workspace(&state, &workspace, req.task).await?;
    let workspace = attach_workspace_execution_mode(&state, workspace).await;
    Ok((StatusCode::CREATED, Json(CreateTaskByPathResponse { workspace, workspace_created, normalized_root_path, task })))
}

#[derive(Debug, Deserialize)]
pub(super) struct CreateSubtaskRequest {
    title: String,
    #[serde(default)] description: String,
    #[serde(default)] created_by_type: Option<TaskAuthorType>,
    #[serde(default)] created_by_id: Option<String>,
    priority: Option<i32>, priority_level: Option<String>, isolation_mode: Option<IsolationMode>, approval_policy: Option<ApprovalPolicy>,
    #[serde(default)] write_scope: Vec<String>,
    #[serde(default)] read_scope: Vec<String>,
    preferred_provider: Option<AgentProvider>, edge_kind: Option<EdgeKind>, metadata: Option<Value>,
}

pub(super) async fn create_subtask(State(state): State<AppState>, AxumPath(parent_task_id): AxumPath<String>, Json(req): Json<CreateSubtaskRequest>) -> ApiResult<(StatusCode, Json<Value>)> {
    let parent = state.store.get_task(&parent_task_id).await?;
    let (priority, metadata) = orchestrator::resolve_create_subtask_priority(
        &parent,
        req.priority,
        req.priority_level.as_deref(),
        req.metadata,
    )?;
    let created_by_type = req.created_by_type.unwrap_or(TaskAuthorType::Human);
    let created_by_id = req.created_by_id.unwrap_or_else(|| { if created_by_type == TaskAuthorType::Human { "human_director".to_string() } else { "agent_worker".to_string() } });
    let res = state.store.create_subtask(lokiro_store::CreateSubtaskInput {
            workspace_id: parent.workspace_id, parent_task_id, title: req.title, description: req.description, created_by_type, created_by_id, priority,
            isolation_mode: req.isolation_mode, approval_policy: req.approval_policy, write_scope: req.write_scope, read_scope: req.read_scope, preferred_provider: req.preferred_provider, edge_kind: req.edge_kind, metadata,
        }).await?;
    Ok((StatusCode::CREATED, Json(json!({ "task": res.task, "edge": res.edge, "remaining_child_slots": res.remaining_child_slots, "max_children_per_parent": MAX_CHILDREN_PER_PARENT, }))))
}

#[derive(Debug, Deserialize)]
pub(super) struct DecomposeTaskRequest {
    max_subtasks: Option<usize>, hint: Option<String>,
    #[serde(default)] use_mock: bool,
    #[serde(default)] provider: Option<AgentProvider>,
    #[serde(default)] model: Option<String>,
    #[serde(default)] effort: Option<ReasoningEffort>,
}

pub(super) async fn decompose_task(
    State(state): State<AppState>, AxumPath(task_id): AxumPath<String>, Json(req): Json<DecomposeTaskRequest>,
) -> ApiResult<Json<orchestrator::DecomposeTaskOutcome>> {
    let parent = state.store.get_task(&task_id).await?;
    let clean_model = req.model.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let override_cfg =
        if req.provider.is_some() || clean_model.is_some() || req.effort.is_some() {
            Some(OrchestratorModelOverride { provider: req.provider, model: clean_model, effort: req.effort })
        } else { None };
    let outcome = orchestrator::decompose_task_top_down(&state, &parent.workspace_id, &task_id, req.max_subtasks, req.hint.as_deref(), req.use_mock, override_cfg.as_ref()).await?;
    Ok(Json(outcome))
}

#[derive(Debug, Deserialize)]
pub(super) struct DecomposeBatchRequest {
    task_ids: Vec<String>, max_subtasks: Option<usize>, hint: Option<String>,
    #[serde(default)] use_mock: bool,
    #[serde(default)] provider: Option<AgentProvider>,
    #[serde(default)] model: Option<String>,
    #[serde(default)] effort: Option<ReasoningEffort>,
    max_parallel: Option<usize>,
}

pub(super) async fn decompose_tasks_batch(
    State(state): State<AppState>, AxumPath(workspace_id): AxumPath<String>, Json(req): Json<DecomposeBatchRequest>,
) -> ApiResult<Json<orchestrator::BatchDecomposeOutcome>> {
    if req.task_ids.is_empty() { return Err(LokiroError::Validation("task_ids must not be empty".into()).into()); }
    let clean_model = req.model.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let override_cfg =
        if req.provider.is_some() || clean_model.is_some() || req.effort.is_some() {
            Some(OrchestratorModelOverride { provider: req.provider, model: clean_model, effort: req.effort })
        } else { None };
    let outcome = orchestrator::decompose_tasks_batch(&state, &workspace_id, &req.task_ids, req.max_subtasks, req.hint.as_deref(), req.use_mock, override_cfg.as_ref(), req.max_parallel).await?;
    Ok(Json(outcome))
}

#[derive(Debug, Deserialize)]
pub(super) struct GenerateTaskTitleRequest {
    text: String,
    #[serde(default)] description: Option<String>,
    #[serde(default)] language: Option<String>,
    #[serde(default)] use_mock: bool,
    #[serde(default)] provider: Option<AgentProvider>,
    #[serde(default)] model: Option<String>,
    #[serde(default)] effort: Option<ReasoningEffort>,
}

pub(super) async fn generate_task_title(
    State(state): State<AppState>, AxumPath(workspace_id): AxumPath<String>, Json(req): Json<GenerateTaskTitleRequest>,
) -> ApiResult<Json<orchestrator::GenerateTaskTitleOutcome>> {
    let clean_model = req.model.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let override_cfg =
        if req.provider.is_some() || clean_model.is_some() || req.effort.is_some() {
            Some(OrchestratorModelOverride { provider: req.provider, model: clean_model, effort: req.effort })
        } else { None };
    let outcome = orchestrator::generate_concise_task_title(&state, &workspace_id, &req.text, req.description.as_deref(), req.language.as_deref(), override_cfg.as_ref(), req.use_mock).await?;
    Ok(Json(outcome))
}

pub(super) async fn get_task(State(state): State<AppState>, AxumPath(task_id): AxumPath<String>) -> ApiResult<Json<TaskNode>> { Ok(Json(state.store.get_task(&task_id).await?)) }

#[derive(Debug, Deserialize)]
pub(super) struct UpdateTaskRequest {
    title: Option<String>, description: Option<String>, status: Option<TaskStatus>, priority: Option<i32>, priority_level: Option<String>, isolation_mode: Option<IsolationMode>,
    approval_policy: Option<ApprovalPolicy>, discovery_policy: Option<DiscoveryPolicy>, write_scope: Option<Vec<String>>, read_scope: Option<Vec<String>>, context_doc_ids: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")] assigned_agent_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")] preferred_provider: Option<Option<AgentProvider>>,
    kanban_column: Option<String>, position_x: Option<f64>, position_y: Option<f64>, metadata: Option<Value>, expected_version: Option<i64>,
}

pub(super) async fn update_task(State(state): State<AppState>, AxumPath(task_id): AxumPath<String>, Json(req): Json<UpdateTaskRequest>) -> ApiResult<Json<TaskNode>> {
    let needs_existing = req.priority.is_some()
        || req.priority_level.is_some()
        || req.metadata.as_ref().and_then(|m| m.get("priority_level")).is_some();
    let existing = if needs_existing {
        Some(state.store.get_task(&task_id).await?)
    } else {
        None
    };
    let (priority, metadata) = orchestrator::resolve_update_task_priority(
        existing.as_ref(),
        req.priority,
        req.priority_level.as_deref(),
        req.metadata,
    )?;
    let patch = TaskUpdatePatch {
        title: req.title, description: req.description, status: req.status, priority, isolation_mode: req.isolation_mode, approval_policy: req.approval_policy,
        discovery_policy: req.discovery_policy, write_scope: req.write_scope, read_scope: req.read_scope, context_doc_ids: req.context_doc_ids,
        assigned_agent_id: req.assigned_agent_id, preferred_provider: req.preferred_provider, kanban_column: req.kanban_column, position_x: req.position_x, position_y: req.position_y, metadata, expected_version: req.expected_version,
    };
    let status_requested = patch.status.is_some();
    let updated = state.store.update_task(&task_id, patch).await?;
    if status_requested && !matches!(updated.status, TaskStatus::Claimed | TaskStatus::Running) {
        let _ = state.lease_mgr.release_for_task(&updated.id);
        state.reconcile_workspace_leases(&updated.workspace_id).await;
    }
    Ok(Json(updated))
}

pub(super) async fn delete_task(State(state): State<AppState>, AxumPath(task_id): AxumPath<String>) -> ApiResult<StatusCode> {
    let outcome = state.store.delete_task(&task_id).await?;
    for tid in &outcome.deleted_task_ids { let _ = state.lease_mgr.release_for_task(tid); }
    state.reconcile_workspace_leases(&outcome.workspace_id).await;

    for approval_id in &outcome.expired_approval_ids { let _ = state.relay_runtime_approval(approval_id, false).await; }

    if !outcome.deleted_task_ids.is_empty() {
        let deleted_set: std::collections::HashSet<&str> = outcome.deleted_task_ids.iter().map(String::as_str).collect();
        let mut in_flight = state.in_flight_steps.lock().await;
        let mut deferred = state.deferred_redispatch_steps.lock().await;
        in_flight.retain(|(_run_id, tid)| !deleted_set.contains(tid.as_str()));
        deferred.retain(|(_run_id, tid)| !deleted_set.contains(tid.as_str()));
    }

    if !outcome.orphaned_worktrees.is_empty() { orchestrator::cleanup_orphaned_worktree_records(&state, outcome.orphaned_worktrees).await; }

    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn list_edges(State(state): State<AppState>, AxumPath(id): AxumPath<String>) -> ApiResult<Json<Vec<TaskEdge>>> {
    let _ = state.store.get_workspace(&id).await?;
    Ok(Json(state.store.list_edges(&id).await?))
}

#[derive(Debug, Deserialize)]
pub(super) struct CreateEdgeRequest { from_task_id: String, to_task_id: String, kind: EdgeKind, condition: Option<String> }

pub(super) async fn create_edge(State(state): State<AppState>, AxumPath(id): AxumPath<String>, Json(req): Json<CreateEdgeRequest>) -> ApiResult<(StatusCode, Json<TaskEdge>)> {
    let _ = state.store.get_workspace(&id).await?;
    let from = state.store.get_task(&req.from_task_id).await?;
    let to = state.store.get_task(&req.to_task_id).await?;
    if from.workspace_id != id || to.workspace_id != id {
        return Err(LokiroError::Validation("edge endpoints must belong to the target workspace".into()).into());
    }
    if req.from_task_id == req.to_task_id { return Err(LokiroError::CycleDetected(vec![req.from_task_id]).into()); }
    let edge = TaskEdge { id: Uuid::new_v4().to_string(), workspace_id: id, from_task_id: req.from_task_id, to_task_id: req.to_task_id, kind: req.kind, condition: req.condition, created_at: Utc::now() };
    let created = state.store.create_edge(edge).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

pub(super) async fn delete_edge(State(state): State<AppState>, AxumPath(edge_id): AxumPath<String>) -> ApiResult<StatusCode> {
    state.store.delete_edge(&edge_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// =============================================================================
// Compiler & Workflow Runs
// =============================================================================

pub(super) async fn compile_workspace(State(state): State<AppState>, AxumPath(id): AxumPath<String>, Json(options): Json<CompileOptions>) -> ApiResult<Json<CompiledPlan>> {
    let ws = state.store.get_workspace(&id).await?;
    let tasks = state.store.list_tasks(&id, None).await?;
    let edges = state.store.list_edges(&id).await?;
    let docs = if options.include_pinned_context { state.store.list_context_docs(&id).await? } else { state.store.list_context_docs(&id).await?.into_iter().filter(|d| !d.pinned).collect() };

    let mut plan =
        compile_workflow_with_docs(&tasks, &edges, &docs, &options.entry_task_ids, &options)?;

    let worktree_task_ids: Vec<String> = plan.tasks.iter().filter(|t| t.isolation_mode == IsolationMode::GitWorktree).map(|t| t.task_id.clone()).collect();
    if !worktree_task_ids.is_empty() {
        let mut dirty = state.worktree_mgr.list_dirty_paths(Path::new(&ws.root_path)).await;
        if !dirty.is_empty() {
            dirty.sort();
            const MAX_DIRTY_EXAMPLES: usize = 5;
            let sample_paths = dirty.iter().take(MAX_DIRTY_EXAMPLES).cloned().collect::<Vec<_>>().join(", ");
            let extra = dirty.len().saturating_sub(MAX_DIRTY_EXAMPLES);
            let paths_detail = if extra > 0 { format!("{sample_paths}, +{extra} more") } else { sample_paths };
            plan.diagnostics.push(CompilerDiagnostic {
                code: "DIRTY_WORKSPACE_REPO".to_string(), severity: DiagnosticSeverity::Warning,
                message: format!(
                    "Workspace '{}' ({}) Git repository has {} uncommitted/untracked path(s): [{}]; git_worktree tasks branch from HEAD and will not include uncommitted edits (merge back may conflict).",
                    ws.name, ws.root_path, dirty.len(), paths_detail
                ),
                task_ids: worktree_task_ids,
            });
        }
    }

    let _ = state.store.append_audit_event(&id, None, None, None, "run.compiled", "human_director", json!({ "plan_hash": plan.plan_hash, "task_count": plan.tasks.len(), "has_errors": plan.has_errors })).await;
    Ok(Json(plan))
}

// PARENT_ROLLUP_SWAP: Once `WorkflowRun.execution_mode` lands in `lokiro-core`/`lokiro-store`,
// remove `WorkflowRunWithExecutionMode` and serialize `WorkflowRun` directly.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct WorkflowRunWithExecutionMode {
    #[serde(flatten)]
    pub(super) run: WorkflowRun,
    #[serde(default)]
    pub(super) execution_mode: ExecutionMode,
}

async fn attach_run_execution_mode(state: &AppState, run: WorkflowRun) -> WorkflowRunWithExecutionMode {
    let execution_mode = orchestrator::resolve_run_execution_mode(state, &run.workspace_id, &run.id).await;
    WorkflowRunWithExecutionMode { run, execution_mode }
}

#[derive(Debug, Deserialize)]
pub(super) struct StartRunRequest {
    entry_task_ids: Vec<String>,
    #[serde(default = "default_true")] include_pinned_context: bool,
    triggered_by: Option<String>,
    #[serde(default)] dispatch_mock_agents: bool,
    #[serde(default)] dispatch_live_agents: bool,
    /// When true, resets already-completed/failed/blocked/claimed/running tasks in the entry subgraph to Ready
    /// before compiling and starting the run so every node in the subgraph executes fresh.
    #[serde(default)] reset_done_tasks: bool,
    /// When true (default: `!reset_done_tasks`), preserves Done/InReview progress and adopts prior worktree checkpoints.
    #[serde(default)] resume_from_checkpoint: Option<bool>,
    /// When true (default: true), atomically supersedes overlapping active runs and aborts hung workers.
    #[serde(default)] supersede_active_runs: Option<bool>,
    #[serde(default)] default_provider: Option<AgentProvider>,
    #[serde(default)] default_model: Option<String>,
    #[serde(default)] default_effort: Option<ReasoningEffort>,
    #[serde(default)] run_mode: Option<RunMode>,
    #[serde(default)] execution_mode: Option<ExecutionMode>,
}

#[derive(Debug, Serialize)]
pub(super) struct WorkflowRunDetail { run: WorkflowRunWithExecutionMode, steps: Vec<RunStep> }

pub(super) async fn start_run(State(state): State<AppState>, AxumPath(id): AxumPath<String>, Json(req): Json<StartRunRequest>) -> ApiResult<(StatusCode, Json<WorkflowRunDetail>)> {
    let ws = state.store.get_workspace(&id).await?;
    let mut tasks = state.store.list_tasks(&id, None).await?;
    let edges = state.store.list_edges(&id).await?;
    let docs = if req.include_pinned_context { state.store.list_context_docs(&id).await? } else { state.store.list_context_docs(&id).await?.into_iter().filter(|d| !d.pinned).collect() };

    let options = CompileOptions { entry_task_ids: req.entry_task_ids.clone(), include_pinned_context: req.include_pinned_context };
    let mut plan = compile_workflow_with_docs(&tasks, &edges, &docs, &req.entry_task_ids, &options)?;

    let resume_from_checkpoint = req.resume_from_checkpoint.unwrap_or(!req.reset_done_tasks);
    let supersede_active_runs = req.supersede_active_runs.unwrap_or(true);

    if req.reset_done_tasks && !plan.has_errors {
        let mut reset_any = false;
        let included_ids = plan.included_task_ids.clone();
        let _ = state.store.cancel_active_runtime_jobs_for_tasks(&included_ids, "reset for fresh run").await;
        orchestrator::cleanup_worktree_checkpoints_for_tasks(&state, &included_ids).await;
        for tid in &included_ids {
            if let Some(t) = tasks.iter().find(|t| &t.id == tid)
                && matches!(t.status, TaskStatus::Done | TaskStatus::Failed | TaskStatus::InReview | TaskStatus::Blocked | TaskStatus::Claimed | TaskStatus::Running)
            {
                let _ = state.store.update_task(tid, TaskUpdatePatch { status: Some(TaskStatus::Ready), assigned_agent_id: Some(None), kanban_column: Some("ready".to_string()), ..Default::default() }).await?;
                reset_any = true;
            }
        }
        if reset_any {
            tasks = state.store.list_tasks(&id, None).await?;
            plan = compile_workflow_with_docs(&tasks, &edges, &docs, &req.entry_task_ids, &options)?;
        }
    }

    let triggered_by = req.triggered_by.as_deref().unwrap_or("human_director");
    let run_mode = req.run_mode.unwrap_or(ws.default_run_mode);
    let execution_mode = match req.execution_mode {
        Some(m) => m,
        None => orchestrator::resolve_workspace_execution_mode(&state, &id).await,
    };
    let started = state.store.start_run_with_options(
        &id,
        plan,
        triggered_by,
        lokiro_store::StartRunOptions { resume_from_checkpoint, supersede_active_runs, run_mode },
    ).await?;
    let run = started.run;
    let steps = started.steps;

    let is_turbo = run.run_mode == RunMode::Turbo;
    state.set_run_turbo_mode(&run.id, is_turbo).await;
    orchestrator::initialize_run_execution_mode(&state, &id, &run.id, execution_mode).await;

    for old_run_id in &started.superseded_run_ids {
        orchestrator::abort_and_checkpoint_superseded_run(&state, old_run_id, resume_from_checkpoint).await;
    }

    state.reconcile_workspace_leases(&id).await;

    let clean_model = req.default_model.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let dispatch_mode = if req.dispatch_mock_agents { RunDispatchMode::Mock } else if req.dispatch_live_agents { RunDispatchMode::Live } else { RunDispatchMode::None };
    state.store.upsert_run_runtime_state(RunRuntimeState {
            run_id: run.id.clone(), workspace_id: id.clone(), dispatch_mode, decomposing: false, override_provider: req.default_provider, override_model: clean_model,
            override_effort: req.default_effort, recovery_attempts: 0, last_error: None, updated_at: Utc::now(),
        }).await?;

    if is_turbo {
        let _ = state
            .orchestrator_tx
            .send(OrchestratorCommand::SetRunTurboMode { run_id: run.id.clone(), enabled: true })
            .await;
    }

    if req.dispatch_mock_agents {
        let _ = state.orchestrator_tx.send(OrchestratorCommand::DispatchMock { run_id: run.id.clone(), }).await;
    } else if req.dispatch_live_agents { let _ = state.orchestrator_tx.send(OrchestratorCommand::DispatchLive { run_id: run.id.clone(), }).await; }

    Ok((StatusCode::CREATED, Json(WorkflowRunDetail { run: WorkflowRunWithExecutionMode { run, execution_mode }, steps })))
}

pub(super) async fn list_runs(State(state): State<AppState>, AxumPath(id): AxumPath<String>) -> ApiResult<Json<Vec<WorkflowRunWithExecutionMode>>> {
    let _ = state.store.get_workspace(&id).await?;
    let runs = state.store.list_runs(&id).await?;
    let mut out = Vec::with_capacity(runs.len());
    for run in runs {
        out.push(attach_run_execution_mode(&state, run).await);
    }
    Ok(Json(out))
}

pub(super) async fn get_run_detail(State(state): State<AppState>, AxumPath(run_id): AxumPath<String>) -> ApiResult<Json<WorkflowRunDetail>> {
    let run = state.store.get_run(&run_id).await?;
    let steps = state.store.list_run_steps(&run_id).await?;
    let run = attach_run_execution_mode(&state, run).await;
    Ok(Json(WorkflowRunDetail { run, steps }))
}

#[derive(Debug, Deserialize)]
pub(super) struct UpdateRunModeRequest {
    run_mode: RunMode,
    actor: Option<String>,
}

pub(super) async fn update_run_mode(
    State(state): State<AppState>,
    AxumPath(run_id): AxumPath<String>,
    Json(req): Json<UpdateRunModeRequest>,
) -> ApiResult<Json<WorkflowRunWithExecutionMode>> {
    let actor = req
        .actor
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("human_director");
    let run = state.store.update_run_mode(&run_id, req.run_mode, actor).await?;
    let is_turbo = run.run_mode == RunMode::Turbo;
    state.set_run_turbo_mode(&run.id, is_turbo).await;
    let _ = state
        .orchestrator_tx
        .send(OrchestratorCommand::SetRunTurboMode { run_id: run.id.clone(), enabled: is_turbo })
        .await;
    Ok(Json(attach_run_execution_mode(&state, run).await))
}

#[derive(Debug, Deserialize)]
pub(super) struct UpdateRunExecutionModeRequest {
    execution_mode: ExecutionMode,
    actor: Option<String>,
}

pub(super) async fn update_run_execution_mode(
    State(state): State<AppState>,
    AxumPath(run_id): AxumPath<String>,
    Json(req): Json<UpdateRunExecutionModeRequest>,
) -> ApiResult<Json<WorkflowRunWithExecutionMode>> {
    let actor = req
        .actor
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("human_director");
    let (run, _prev) = orchestrator::update_run_execution_mode_persisted(&state, &run_id, req.execution_mode, actor).await?;
    let _ = state
        .orchestrator_tx
        .send(OrchestratorCommand::SetRunExecutionMode {
            run_id: run.id.clone(),
            execution_mode: req.execution_mode,
        })
        .await;
    Ok(Json(WorkflowRunWithExecutionMode { run, execution_mode: req.execution_mode }))
}

pub(super) async fn pause_run(State(state): State<AppState>, AxumPath(run_id): AxumPath<String>) -> ApiResult<Json<WorkflowRunWithExecutionMode>> {
    let run = state.store.update_run_status(&run_id, RunStatus::Paused, "human_director").await?;
    Ok(Json(attach_run_execution_mode(&state, run).await))
}

pub(super) async fn resume_run(State(state): State<AppState>, AxumPath(run_id): AxumPath<String>) -> ApiResult<Json<WorkflowRunWithExecutionMode>> {
    let run = state.store.reopen_run_for_resume(&run_id, "human_director").await?;
    state.reconcile_workspace_leases(&run.workspace_id).await;
    let _ = state.orchestrator_tx.send(OrchestratorCommand::RunResumed { run_id: run.id.clone(), }).await;
    Ok(Json(attach_run_execution_mode(&state, run).await))
}

pub(super) async fn cancel_run(State(state): State<AppState>, AxumPath(run_id): AxumPath<String>) -> ApiResult<Json<WorkflowRunWithExecutionMode>> {
    let run = state.store.update_run_status(&run_id, RunStatus::Cancelled, "human_director").await?;
    let _ = state.lease_mgr.release_for_run(&run_id);
    state.reconcile_workspace_leases(&run.workspace_id).await;
    let _ = state.orchestrator_tx.send(OrchestratorCommand::RunCancelled { run_id: run.id.clone(), }).await;
    Ok(Json(attach_run_execution_mode(&state, run).await))
}

pub(super) async fn dispatch_mock_run(State(state): State<AppState>, AxumPath(run_id): AxumPath<String>) -> ApiResult<Json<WorkflowRunDetail>> {
    orchestrator::dispatch_mock_workers(&state, &run_id).await?;
    let run = state.store.get_run(&run_id).await?;
    let steps = state.store.list_run_steps(&run_id).await?;
    let run = attach_run_execution_mode(&state, run).await;
    Ok(Json(WorkflowRunDetail { run, steps }))
}

pub(super) async fn dispatch_live_run(State(state): State<AppState>, AxumPath(run_id): AxumPath<String>) -> ApiResult<Json<WorkflowRunDetail>> {
    orchestrator::dispatch_live_workers(&state, &run_id).await?;
    let run = state.store.get_run(&run_id).await?;
    let steps = state.store.list_run_steps(&run_id).await?;
    let run = attach_run_execution_mode(&state, run).await;
    Ok(Json(WorkflowRunDetail { run, steps }))
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct RecoverRunRequest {
    #[serde(default)]
    force: bool,
}

pub(super) async fn recover_run(State(state): State<AppState>, AxumPath(run_id): AxumPath<String>, body: axum::body::Bytes) -> ApiResult<Json<orchestrator::RecoveryReport>> {
    let force = if body.iter().all(|b| b.is_ascii_whitespace()) {
        false
    } else {
        serde_json::from_slice::<RecoverRunRequest>(&body)
            .map_err(|err| LokiroError::Validation(format!("invalid recover request payload: {err}")))?
            .force
    };
    let report = orchestrator::recover_run_with_options(&state, &run_id, force).await?;
    if let Ok(run) = state.store.get_run(&run_id).await { state.reconcile_workspace_leases(&run.workspace_id).await; }
    Ok(Json(report))
}

pub(super) async fn get_run_timeline(State(state): State<AppState>, AxumPath(run_id): AxumPath<String>, Query(q): Query<AuditQuery>) -> ApiResult<Json<Vec<AuditEvent>>> {
    let run = state.store.get_run(&run_id).await?;
    Ok(Json(query_enriched_timeline(&state, &run.workspace_id, Some(&run_id), &q).await?))
}

pub(super) async fn get_run_channels(State(state): State<AppState>, AxumPath(run_id): AxumPath<String>) -> ApiResult<Json<Vec<DiscussionChannel>>> {
    let run = state.store.get_run(&run_id).await?;
    Ok(Json(state .store.list_channels(&run.workspace_id, Some(&run_id)) .await?))
}

#[derive(Debug, Deserialize)]
pub(super) struct WorktreeConflictQuery { run_id: Option<String> }

pub(super) async fn list_worktree_conflicts(
    State(state): State<AppState>, AxumPath(id): AxumPath<String>, Query(q): Query<WorktreeConflictQuery>,
) -> ApiResult<Json<Vec<WorktreeMergeConflictRecord>>> {
    let _ = state.store.get_workspace(&id).await?;
    Ok(Json(state .store.list_worktree_merge_conflicts(&id, q.run_id.as_deref()) .await?))
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct RetryWorktreeConflictRequest { guidance: Option<String> }

pub(super) async fn retry_worktree_conflict(
    State(state): State<AppState>, AxumPath(conflict_id): AxumPath<String>, body: Option<Json<RetryWorktreeConflictRequest>>,
) -> ApiResult<Json<WorktreeMergeConflictRecord>> {
    let rec = state.store.get_worktree_merge_conflict(&conflict_id).await?;
    if rec.status != lokiro_store::WorktreeConflictStatus::Resolved {
        let guidance = body.and_then(|Json(r)| r.guidance).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let _ = state.orchestrator_tx.send(OrchestratorCommand::RetryConflictResolution { conflict_id: conflict_id.clone(), human_guidance: guidance }).await;
    }
    Ok(Json(rec))
}
