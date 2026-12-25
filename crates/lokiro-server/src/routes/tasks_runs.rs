use super::*;

#[derive(Debug, Deserialize)]
pub(super) struct TaskFilterQuery { status: Option<TaskStatus> }
pub(super) async fn list_tasks(State(s): State<AppState>, AxumPath(id): AxumPath<String>, Query(q): Query<TaskFilterQuery>) -> ApiResult<Json<Vec<TaskNode>>> {
    let _ = s.store.get_workspace(&id).await?;
    Ok(Json(s.store.list_tasks(&id, q.status).await?))
}

#[derive(Debug, Deserialize)]
pub(super) struct CreateTaskRequest {
    title: String, #[serde(default)] description: String, status: Option<TaskStatus>, priority: Option<i32>, priority_level: Option<String>,
    isolation_mode: Option<IsolationMode>, approval_policy: Option<ApprovalPolicy>, discovery_policy: Option<DiscoveryPolicy>,
    #[serde(default)] write_scope: Vec<String>, #[serde(default)] read_scope: Vec<String>, #[serde(default)] context_doc_ids: Vec<String>,
    assigned_agent_id: Option<String>, preferred_provider: Option<AgentProvider>, kanban_column: Option<String>,
    position_x: Option<f64>, position_y: Option<f64>, metadata: Option<Value>,
    created_by_type: Option<TaskAuthorType>, created_by_id: Option<String>, parent_task_id: Option<String>,
}
pub(super) async fn create_task_in_workspace(state: &AppState, ws: &Workspace, req: CreateTaskRequest) -> ApiResult<TaskNode> {
    require_nonempty(&req.title, "task title must not be empty")?;
    let (priority, metadata) = orchestrator::resolve_create_task_priority(req.priority, req.priority_level.as_deref(), req.metadata)?;
    let (status, created_by_type, now) = (req.status.unwrap_or(TaskStatus::Backlog), req.created_by_type.unwrap_or(TaskAuthorType::Human), Utc::now());
    Ok(state.store.create_task(TaskNode {
        id: Uuid::new_v4().to_string(), workspace_id: ws.id.clone(), title: req.title, description: req.description,
        status, priority, isolation_mode: req.isolation_mode.unwrap_or(ws.default_isolation),
        approval_policy: req.approval_policy.unwrap_or_default(), discovery_policy: req.discovery_policy.unwrap_or_default(),
        write_scope: req.write_scope, read_scope: req.read_scope, context_doc_ids: req.context_doc_ids,
        assigned_agent_id: req.assigned_agent_id, preferred_provider: req.preferred_provider,
        created_by_type, created_by_id: default_author_id(created_by_type, req.created_by_id),
        parent_task_id: req.parent_task_id, kanban_column: req.kanban_column.unwrap_or_else(|| status.as_str().to_string()),
        position_x: req.position_x.unwrap_or(0.0), position_y: req.position_y.unwrap_or(0.0), version: 1,
        metadata, created_at: now, updated_at: now,
    }).await?)
}
pub(super) async fn create_task(State(s): State<AppState>, AxumPath(id): AxumPath<String>, Json(req): Json<CreateTaskRequest>) -> ApiResult<(StatusCode, Json<TaskNode>)> {
    let ws = s.store.get_workspace(&id).await?;
    Ok((StatusCode::CREATED, Json(create_task_in_workspace(&s, &ws, req).await?)))
}
pub(super) async fn create_task_by_path(State(s): State<AppState>, Json(req): Json<CreateTaskByPathRequest>) -> ApiResult<(StatusCode, Json<CreateTaskByPathResponse>)> {
    require_nonempty(&req.working_path, "working_path must not be empty")?;
    require_nonempty(&req.task.title, "task title must not be empty")?;
    let (mut workspace, workspace_created, normalized_root_path) = resolve_or_create_workspace_in_store(
        &s.store, &req.working_path, req.workspace_name.as_deref(), req.workspace_description.as_deref(),
        req.default_isolation, req.default_run_mode, req.antigravity_project_id.as_deref(),
    ).await?;
    if let Some(mode) = req.default_execution_mode
        && let Some(updated) = orchestrator::persist_workspace_execution_mode(&s, &workspace.id, mode, Some("human_director")).await
    {
        workspace = updated;
    } else {
        s.set_workspace_execution_mode(&workspace.id, workspace.default_execution_mode).await;
    }
    let task = create_task_in_workspace(&s, &workspace, req.task).await?;
    Ok((StatusCode::CREATED, Json(CreateTaskByPathResponse { workspace, workspace_created, normalized_root_path, task })))
}

#[derive(Debug, Deserialize)]
pub(super) struct CreateSubtaskRequest {
    title: String, #[serde(default)] description: String, #[serde(default)] created_by_type: Option<TaskAuthorType>,
    #[serde(default)] created_by_id: Option<String>, priority: Option<i32>, priority_level: Option<String>, isolation_mode: Option<IsolationMode>,
    approval_policy: Option<ApprovalPolicy>, #[serde(default)] write_scope: Vec<String>, #[serde(default)] read_scope: Vec<String>,
    preferred_provider: Option<AgentProvider>, edge_kind: Option<EdgeKind>, metadata: Option<Value>,
}
pub(super) async fn create_subtask(State(s): State<AppState>, AxumPath(parent_task_id): AxumPath<String>, Json(req): Json<CreateSubtaskRequest>) -> ApiResult<(StatusCode, Json<Value>)> {
    let (parent, created_by_type) = (s.store.get_task(&parent_task_id).await?, req.created_by_type.unwrap_or(TaskAuthorType::Human));
    let (priority, metadata) = orchestrator::resolve_create_subtask_priority(&parent, req.priority, req.priority_level.as_deref(), req.metadata)?;
    let res = s.store.create_subtask(lokiro_store::CreateSubtaskInput {
        workspace_id: parent.workspace_id, parent_task_id, title: req.title, description: req.description,
        created_by_type, created_by_id: default_author_id(created_by_type, req.created_by_id), priority,
        isolation_mode: req.isolation_mode, approval_policy: req.approval_policy, write_scope: req.write_scope,
        read_scope: req.read_scope, preferred_provider: req.preferred_provider, edge_kind: req.edge_kind, metadata,
    }).await?;
    Ok((StatusCode::CREATED, Json(json!({ "task": res.task, "edge": res.edge, "remaining_child_slots": res.remaining_child_slots, "max_children_per_parent": MAX_CHILDREN_PER_PARENT }))))
}

#[derive(Debug, Deserialize)]
pub(super) struct DecomposeTaskRequest { max_subtasks: Option<usize>, hint: Option<String>, #[serde(default)] use_mock: bool, #[serde(flatten)] model_override: ModelOverrideFields }
pub(super) async fn decompose_task(State(s): State<AppState>, AxumPath(tid): AxumPath<String>, Json(req): Json<DecomposeTaskRequest>) -> ApiResult<Json<orchestrator::DecomposeTaskOutcome>> {
    let (parent, ov) = (s.store.get_task(&tid).await?, req.model_override.into_override());
    Ok(Json(orchestrator::decompose_task_top_down(&s, &parent.workspace_id, &tid, req.max_subtasks, req.hint.as_deref(), req.use_mock, ov.as_ref()).await?))
}

#[derive(Debug, Deserialize)]
pub(super) struct DecomposeBatchRequest { task_ids: Vec<String>, max_subtasks: Option<usize>, hint: Option<String>, #[serde(default)] use_mock: bool, #[serde(flatten)] model_override: ModelOverrideFields, max_parallel: Option<usize> }
pub(super) async fn decompose_tasks_batch(State(s): State<AppState>, AxumPath(ws_id): AxumPath<String>, Json(req): Json<DecomposeBatchRequest>) -> ApiResult<Json<orchestrator::BatchDecomposeOutcome>> {
    if req.task_ids.is_empty() { return Err(LokiroError::Validation("task_ids must not be empty".into()).into()); }
    let ov = req.model_override.into_override();
    Ok(Json(orchestrator::decompose_tasks_batch(&s, &ws_id, &req.task_ids, req.max_subtasks, req.hint.as_deref(), req.use_mock, ov.as_ref(), req.max_parallel).await?))
}

#[derive(Debug, Deserialize)]
pub(super) struct GenerateTaskTitleRequest { text: String, #[serde(default)] description: Option<String>, #[serde(default)] language: Option<String>, #[serde(default)] use_mock: bool, #[serde(flatten)] model_override: ModelOverrideFields }
pub(super) async fn generate_task_title(State(s): State<AppState>, AxumPath(ws_id): AxumPath<String>, Json(req): Json<GenerateTaskTitleRequest>) -> ApiResult<Json<orchestrator::GenerateTaskTitleOutcome>> {
    let ov = req.model_override.into_override();
    Ok(Json(orchestrator::generate_concise_task_title(&s, &ws_id, &req.text, req.description.as_deref(), req.language.as_deref(), ov.as_ref(), req.use_mock).await?))
}

pub(super) async fn get_task(State(s): State<AppState>, AxumPath(tid): AxumPath<String>) -> ApiResult<Json<TaskNode>> { Ok(Json(s.store.get_task(&tid).await?)) }

#[derive(Debug, Deserialize)]
pub(super) struct UpdateTaskRequest {
    title: Option<String>, description: Option<String>, status: Option<TaskStatus>, priority: Option<i32>, priority_level: Option<String>,
    isolation_mode: Option<IsolationMode>, approval_policy: Option<ApprovalPolicy>, discovery_policy: Option<DiscoveryPolicy>,
    write_scope: Option<Vec<String>>, read_scope: Option<Vec<String>>, context_doc_ids: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")] assigned_agent_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")] preferred_provider: Option<Option<AgentProvider>>,
    kanban_column: Option<String>, position_x: Option<f64>, position_y: Option<f64>, metadata: Option<Value>, expected_version: Option<i64>,
}
pub(super) async fn update_task(State(s): State<AppState>, AxumPath(tid): AxumPath<String>, Json(req): Json<UpdateTaskRequest>) -> ApiResult<Json<TaskNode>> {
    let needs_existing = req.priority.is_some() || req.priority_level.is_some() || req.metadata.as_ref().and_then(|m| m.get("priority_level")).is_some();
    let existing = if needs_existing { Some(s.store.get_task(&tid).await?) } else { None };
    let (priority, metadata) = orchestrator::resolve_update_task_priority(existing.as_ref(), req.priority, req.priority_level.as_deref(), req.metadata)?;
    let status_requested = req.status.is_some();
    let updated = s.store.update_task(&tid, TaskUpdatePatch {
        title: req.title, description: req.description, status: req.status, priority, isolation_mode: req.isolation_mode,
        approval_policy: req.approval_policy, discovery_policy: req.discovery_policy, write_scope: req.write_scope, read_scope: req.read_scope,
        context_doc_ids: req.context_doc_ids, assigned_agent_id: req.assigned_agent_id, preferred_provider: req.preferred_provider,
        kanban_column: req.kanban_column, position_x: req.position_x, position_y: req.position_y, metadata, expected_version: req.expected_version,
    }).await?;
    if status_requested && !matches!(updated.status, TaskStatus::Claimed | TaskStatus::Running) {
        let _ = s.lease_mgr.release_for_task(&updated.id);
        s.reconcile_workspace_leases(&updated.workspace_id).await;
    }
    Ok(Json(updated))
}

pub(super) async fn delete_task(State(s): State<AppState>, AxumPath(tid): AxumPath<String>) -> ApiResult<StatusCode> {
    let outcome = s.store.delete_task(&tid).await?;
    for id in &outcome.deleted_task_ids { let _ = s.lease_mgr.release_for_task(id); }
    s.reconcile_workspace_leases(&outcome.workspace_id).await;
    for aid in &outcome.expired_approval_ids { let _ = s.relay_runtime_approval(aid, false).await; }
    if !outcome.deleted_task_ids.is_empty() {
        let deleted: std::collections::HashSet<&str> = outcome.deleted_task_ids.iter().map(String::as_str).collect();
        let (mut in_flight, mut deferred) = (s.in_flight_steps.lock().await, s.deferred_redispatch_steps.lock().await);
        in_flight.retain(|(_, t)| !deleted.contains(t.as_str()));
        deferred.retain(|(_, t)| !deleted.contains(t.as_str()));
    }
    if !outcome.orphaned_worktrees.is_empty() { orchestrator::cleanup_orphaned_worktree_records(&s, outcome.orphaned_worktrees).await; }
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn list_edges(State(s): State<AppState>, AxumPath(id): AxumPath<String>) -> ApiResult<Json<Vec<TaskEdge>>> {
    let _ = s.store.get_workspace(&id).await?;
    Ok(Json(s.store.list_edges(&id).await?))
}
#[derive(Debug, Deserialize)]
pub(super) struct CreateEdgeRequest { from_task_id: String, to_task_id: String, kind: EdgeKind, condition: Option<String> }
pub(super) async fn create_edge(State(s): State<AppState>, AxumPath(id): AxumPath<String>, Json(req): Json<CreateEdgeRequest>) -> ApiResult<(StatusCode, Json<TaskEdge>)> {
    let _ = s.store.get_workspace(&id).await?;
    let (from, to) = (s.store.get_task(&req.from_task_id).await?, s.store.get_task(&req.to_task_id).await?);
    if from.workspace_id != id || to.workspace_id != id { return Err(LokiroError::Validation("edge endpoints must belong to the target workspace".into()).into()); }
    if req.from_task_id == req.to_task_id { return Err(LokiroError::CycleDetected(vec![req.from_task_id]).into()); }
    let edge = TaskEdge { id: Uuid::new_v4().to_string(), workspace_id: id, from_task_id: req.from_task_id, to_task_id: req.to_task_id, kind: req.kind, condition: req.condition, created_at: Utc::now() };
    Ok((StatusCode::CREATED, Json(s.store.create_edge(edge).await?)))
}
pub(super) async fn delete_edge(State(s): State<AppState>, AxumPath(edge_id): AxumPath<String>) -> ApiResult<StatusCode> {
    s.store.delete_edge(&edge_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn load_compile_inputs(s: &AppState, id: &str, include_pinned: bool) -> ApiResult<(Workspace, Vec<TaskNode>, Vec<TaskEdge>, Vec<MasterContextDoc>)> {
    let (ws, tasks, edges, all_docs) = tokio::try_join!(s.store.get_workspace(id), s.store.list_tasks(id, None), s.store.list_edges(id), s.store.list_context_docs(id))?;
    let docs = if include_pinned { all_docs } else { all_docs.into_iter().filter(|d| !d.pinned).collect() };
    Ok((ws, tasks, edges, docs))
}

pub(super) async fn compile_workspace(State(s): State<AppState>, AxumPath(id): AxumPath<String>, Json(options): Json<CompileOptions>) -> ApiResult<Json<CompiledPlan>> {
    let (ws, tasks, edges, docs) = load_compile_inputs(&s, &id, options.include_pinned_context).await?;
    let mut plan = compile_workflow_with_docs(&tasks, &edges, &docs, &options.entry_task_ids, &options)?;
    let wt_ids: Vec<String> = plan.tasks.iter().filter(|t| t.isolation_mode == IsolationMode::GitWorktree).map(|t| t.task_id.clone()).collect();
    if !wt_ids.is_empty() {
        let mut dirty = s.worktree_mgr.list_dirty_paths(Path::new(&ws.root_path)).await;
        if !dirty.is_empty() {
            dirty.sort();
            let sample = dirty.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
            let detail = if dirty.len() > 5 { format!("{sample}, +{} more", dirty.len() - 5) } else { sample };
            plan.diagnostics.push(CompilerDiagnostic {
                code: "DIRTY_WORKSPACE_REPO".to_string(), severity: DiagnosticSeverity::Warning, task_ids: wt_ids,
                message: format!("Workspace '{}' ({}) Git repository has {} uncommitted/untracked path(s): [{detail}]; git_worktree tasks branch from HEAD and will not include uncommitted edits (merge back may conflict).", ws.name, ws.root_path, dirty.len()),
            });
        }
    }
    let _ = s.store.append_audit_event(&id, None, None, None, "run.compiled", "human_director", json!({ "plan_hash": plan.plan_hash, "task_count": plan.tasks.len(), "has_errors": plan.has_errors })).await;
    Ok(Json(plan))
}

#[derive(Debug, Deserialize)]
pub(super) struct StartRunRequest {
    entry_task_ids: Vec<String>, #[serde(default = "default_true")] include_pinned_context: bool, triggered_by: Option<String>,
    #[serde(default)] dispatch_mock_agents: bool, #[serde(default)] dispatch_live_agents: bool, #[serde(default)] reset_done_tasks: bool,
    #[serde(default)] resume_from_checkpoint: Option<bool>, #[serde(default)] supersede_active_runs: Option<bool>,
    #[serde(default)] default_provider: Option<AgentProvider>, #[serde(default)] default_model: Option<String>,
    #[serde(default)] default_effort: Option<ReasoningEffort>, #[serde(default)] run_mode: Option<RunMode>,
    #[serde(default)] execution_mode: Option<ExecutionMode>,
}
#[derive(Debug, Serialize)]
pub(super) struct WorkflowRunDetail { run: WorkflowRun, steps: Vec<RunStep> }
async fn load_run_detail(s: &AppState, run_id: &str) -> ApiResult<Json<WorkflowRunDetail>> {
    let run = s.store.get_run(run_id).await?;
    let steps = s.store.list_run_steps(run_id).await?;
    s.set_run_execution_mode(&run.id, run.execution_mode).await;
    Ok(Json(WorkflowRunDetail { run, steps }))
}

pub(super) async fn start_run(State(s): State<AppState>, AxumPath(id): AxumPath<String>, Json(req): Json<StartRunRequest>) -> ApiResult<(StatusCode, Json<WorkflowRunDetail>)> {
    let (ws, mut tasks, edges, docs) = load_compile_inputs(&s, &id, req.include_pinned_context).await?;
    let options = CompileOptions { entry_task_ids: req.entry_task_ids.clone(), include_pinned_context: req.include_pinned_context };
    let mut plan = compile_workflow_with_docs(&tasks, &edges, &docs, &req.entry_task_ids, &options)?;
    let resume_from_checkpoint = req.resume_from_checkpoint.unwrap_or(!req.reset_done_tasks);

    if req.reset_done_tasks && !plan.has_errors {
        let mut reset_any = false;
        let ids = plan.included_task_ids.clone();
        let _ = s.store.cancel_active_runtime_jobs_for_tasks(&ids, "reset for fresh run").await;
        orchestrator::cleanup_worktree_checkpoints_for_tasks(&s, &ids).await;
        for tid in &ids {
            if tasks.iter().any(|t| &t.id == tid && matches!(t.status, TaskStatus::Done | TaskStatus::Failed | TaskStatus::InReview | TaskStatus::Blocked | TaskStatus::Claimed | TaskStatus::Running)) {
                let _ = s.store.update_task(tid, TaskUpdatePatch { status: Some(TaskStatus::Ready), assigned_agent_id: Some(None), kanban_column: Some("ready".to_string()), ..Default::default() }).await?;
                reset_any = true;
            }
        }
        if reset_any { tasks = s.store.list_tasks(&id, None).await?; plan = compile_workflow_with_docs(&tasks, &edges, &docs, &req.entry_task_ids, &options)?; }
    }

    let execution_mode = req.execution_mode.unwrap_or(ws.default_execution_mode);
    let started = s.store.start_run_with_options(&id, plan, req.triggered_by.as_deref().unwrap_or("human_director"), lokiro_store::StartRunOptions {
        resume_from_checkpoint, supersede_active_runs: req.supersede_active_runs.unwrap_or(true), run_mode: req.run_mode.unwrap_or(ws.default_run_mode), execution_mode,
    }).await?;
    let (run, steps) = (started.run, started.steps);
    let is_turbo = run.run_mode == RunMode::Turbo;
    s.set_run_turbo_mode(&run.id, is_turbo).await;
    orchestrator::initialize_run_execution_mode(&s, &id, &run.id, run.execution_mode).await;
    for old_id in &started.superseded_run_ids { orchestrator::abort_and_checkpoint_superseded_run(&s, old_id, resume_from_checkpoint).await; }
    s.reconcile_workspace_leases(&id).await;

    let dispatch_mode = if req.dispatch_mock_agents { RunDispatchMode::Mock } else if req.dispatch_live_agents { RunDispatchMode::Live } else { RunDispatchMode::None };
    s.store.upsert_run_runtime_state(RunRuntimeState {
        run_id: run.id.clone(), workspace_id: id, dispatch_mode, decomposing: false, override_provider: req.default_provider,
        override_model: trim_opt(req.default_model), override_effort: req.default_effort, recovery_attempts: 0, last_error: None, updated_at: Utc::now(),
    }).await?;
    if is_turbo { let _ = s.orchestrator_tx.send(OrchestratorCommand::SetRunTurboMode { run_id: run.id.clone(), enabled: true }).await; }
    if req.dispatch_mock_agents { let _ = s.orchestrator_tx.send(OrchestratorCommand::DispatchMock { run_id: run.id.clone() }).await; }
    else if req.dispatch_live_agents { let _ = s.orchestrator_tx.send(OrchestratorCommand::DispatchLive { run_id: run.id.clone() }).await; }
    Ok((StatusCode::CREATED, Json(WorkflowRunDetail { run, steps })))
}

pub(super) async fn list_runs(State(s): State<AppState>, AxumPath(id): AxumPath<String>) -> ApiResult<Json<Vec<WorkflowRun>>> {
    let _ = s.store.get_workspace(&id).await?;
    let runs = s.store.list_runs(&id).await?;
    for run in &runs { s.set_run_execution_mode(&run.id, run.execution_mode).await; }
    Ok(Json(runs))
}
pub(super) async fn get_run_detail(State(s): State<AppState>, AxumPath(rid): AxumPath<String>) -> ApiResult<Json<WorkflowRunDetail>> { load_run_detail(&s, &rid).await }

#[derive(Debug, Deserialize)]
pub(super) struct UpdateRunModeRequest { run_mode: RunMode, actor: Option<String> }
pub(super) async fn update_run_mode(State(s): State<AppState>, AxumPath(rid): AxumPath<String>, Json(req): Json<UpdateRunModeRequest>) -> ApiResult<Json<WorkflowRun>> {
    let run = s.store.update_run_mode(&rid, req.run_mode, trim_opt_str(req.actor.as_deref()).unwrap_or("human_director")).await?;
    let is_turbo = run.run_mode == RunMode::Turbo;
    s.set_run_turbo_mode(&run.id, is_turbo).await;
    let _ = s.orchestrator_tx.send(OrchestratorCommand::SetRunTurboMode { run_id: run.id.clone(), enabled: is_turbo }).await;
    Ok(Json(run))
}
#[derive(Debug, Deserialize)]
pub(super) struct UpdateRunExecutionModeRequest { execution_mode: ExecutionMode, actor: Option<String> }
pub(super) async fn update_run_execution_mode(State(s): State<AppState>, AxumPath(rid): AxumPath<String>, Json(req): Json<UpdateRunExecutionModeRequest>) -> ApiResult<Json<WorkflowRun>> {
    let actor = trim_opt_str(req.actor.as_deref()).unwrap_or("human_director");
    let (run, _next_mode) = orchestrator::update_run_execution_mode_persisted(&s, &rid, req.execution_mode, actor).await?;
    let _ = s.orchestrator_tx.send(OrchestratorCommand::SetRunExecutionMode { run_id: run.id.clone(), execution_mode: req.execution_mode }).await;
    Ok(Json(run))
}
pub(super) async fn pause_run(State(s): State<AppState>, AxumPath(rid): AxumPath<String>) -> ApiResult<Json<WorkflowRun>> {
    Ok(Json(s.store.update_run_status(&rid, RunStatus::Paused, "human_director").await?))
}
pub(super) async fn resume_run(State(s): State<AppState>, AxumPath(rid): AxumPath<String>) -> ApiResult<Json<WorkflowRun>> {
    let run = s.store.reopen_run_for_resume(&rid, "human_director").await?;
    s.reconcile_workspace_leases(&run.workspace_id).await;
    let _ = s.orchestrator_tx.send(OrchestratorCommand::RunResumed { run_id: run.id.clone() }).await;
    Ok(Json(run))
}
pub(super) async fn cancel_run(State(s): State<AppState>, AxumPath(rid): AxumPath<String>) -> ApiResult<Json<WorkflowRun>> {
    let run = s.store.update_run_status(&rid, RunStatus::Cancelled, "human_director").await?;
    let _ = s.lease_mgr.release_for_run(&rid);
    s.reconcile_workspace_leases(&run.workspace_id).await;
    let _ = s.orchestrator_tx.send(OrchestratorCommand::RunCancelled { run_id: run.id.clone() }).await;
    Ok(Json(run))
}
pub(super) async fn dispatch_mock_run(State(s): State<AppState>, AxumPath(rid): AxumPath<String>) -> ApiResult<Json<WorkflowRunDetail>> {
    orchestrator::dispatch_mock_workers(&s, &rid).await?;
    load_run_detail(&s, &rid).await
}
pub(super) async fn dispatch_live_run(State(s): State<AppState>, AxumPath(rid): AxumPath<String>) -> ApiResult<Json<WorkflowRunDetail>> {
    orchestrator::dispatch_live_workers(&s, &rid).await?;
    load_run_detail(&s, &rid).await
}

#[derive(Debug, Default, Deserialize)]
struct RecoverRunRequest { #[serde(default)] force: bool }
pub(super) async fn recover_run(State(s): State<AppState>, AxumPath(rid): AxumPath<String>, body: axum::body::Bytes) -> ApiResult<Json<orchestrator::RecoveryReport>> {
    let req: RecoverRunRequest = parse_optional_json_body(&body, "recover request")?;
    let report = orchestrator::recover_run_with_options(&s, &rid, req.force).await?;
    if let Ok(run) = s.store.get_run(&rid).await { s.reconcile_workspace_leases(&run.workspace_id).await; }
    Ok(Json(report))
}
pub(super) async fn get_run_timeline(State(s): State<AppState>, AxumPath(rid): AxumPath<String>, Query(q): Query<AuditQuery>) -> ApiResult<Json<Vec<AuditEvent>>> {
    let run = s.store.get_run(&rid).await?;
    Ok(Json(query_enriched_timeline(&s, &run.workspace_id, Some(&rid), &q).await?))
}
pub(super) async fn get_run_channels(State(s): State<AppState>, AxumPath(rid): AxumPath<String>) -> ApiResult<Json<Vec<DiscussionChannel>>> {
    let run = s.store.get_run(&rid).await?;
    Ok(Json(s.store.list_channels(&run.workspace_id, Some(&rid)).await?))
}
pub(super) async fn list_worktree_conflicts(State(s): State<AppState>, AxumPath(id): AxumPath<String>, Query(q): Query<RunIdQuery>) -> ApiResult<Json<Vec<WorktreeMergeConflictRecord>>> {
    let _ = s.store.get_workspace(&id).await?;
    Ok(Json(s.store.list_worktree_merge_conflicts(&id, q.run_id.as_deref()).await?))
}
#[derive(Debug, Default, Deserialize)]
pub(super) struct RetryWorktreeConflictRequest { guidance: Option<String> }
pub(super) async fn retry_worktree_conflict(State(s): State<AppState>, AxumPath(conflict_id): AxumPath<String>, body: Option<Json<RetryWorktreeConflictRequest>>) -> ApiResult<Json<WorktreeMergeConflictRecord>> {
    let rec = s.store.get_worktree_merge_conflict(&conflict_id).await?;
    if rec.status != lokiro_store::WorktreeConflictStatus::Resolved {
        let human_guidance = trim_opt(body.and_then(|Json(r)| r.guidance));
        let _ = s.orchestrator_tx.send(OrchestratorCommand::RetryConflictResolution { conflict_id, human_guidance }).await;
    }
    Ok(Json(rec))
}
