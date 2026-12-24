use super::*;

// =============================================================================
// To-Do List Intake, Workspace Binding, Auto-Execution & Result Return API
// =============================================================================

#[derive(Debug, Default, Deserialize)]
pub(super) struct ListTodosQuery {
    workspace_id: Option<String>,
    unbound_only: Option<bool>,
    status: Option<TodoStatus>,
    priority: Option<TodoPriority>,
    q: Option<String>,
    limit: Option<usize>,
    refresh: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ListWorkspaceTodosQuery {
    status: Option<TodoStatus>,
    priority: Option<TodoPriority>,
    q: Option<String>,
    limit: Option<usize>,
    refresh: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct TodoDetailQuery {
    refresh: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub(super) struct CreateTodoRequest {
    title: String,
    #[serde(default)]
    description: Option<String>,
    source: Option<String>,
    status: Option<TodoStatus>,
    priority: Option<TodoPriority>,
    #[serde(default)]
    auto_run: Option<bool>,
    #[serde(default)]
    event_payload: Option<Value>,
    #[serde(default, alias = "next_run_at")]
    scheduled_at: Option<DateTime<Utc>>,
    cron_expr: Option<String>,
    #[serde(default)]
    schedule_kind: Option<TodoScheduleKind>,
    preferred_provider: Option<AgentProvider>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<ReasoningEffort>,
    result_summary: Option<String>,
    result_payload: Option<Value>,
    #[serde(alias = "error_message")]
    last_error: Option<String>,
    linked_task_id: Option<String>,
    linked_run_id: Option<String>,
    metadata: Option<Value>,
    workspace_id: Option<String>,
    working_path: Option<String>,
    workspace_name: Option<String>,
    workspace_description: Option<String>,
    default_isolation: Option<IsolationMode>,
    #[serde(default)]
    default_run_mode: Option<RunMode>,
    antigravity_project_id: Option<String>,
    refresh: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct UpdateTodoRequest {
    #[serde(default, deserialize_with = "deserialize_double_option")]
    workspace_id: Option<Option<String>>,
    working_path: Option<String>,
    workspace_name: Option<String>,
    workspace_description: Option<String>,
    default_isolation: Option<IsolationMode>,
    #[serde(default)]
    default_run_mode: Option<RunMode>,
    antigravity_project_id: Option<String>,
    title: Option<String>,
    description: Option<String>,
    source: Option<String>,
    status: Option<TodoStatus>,
    priority: Option<TodoPriority>,
    auto_run: Option<bool>,
    event_payload: Option<Value>,
    #[serde(default, alias = "next_run_at", deserialize_with = "deserialize_double_option")]
    scheduled_at: Option<Option<DateTime<Utc>>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    cron_expr: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    schedule_kind: Option<Option<TodoScheduleKind>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    preferred_provider: Option<Option<AgentProvider>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    model: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    effort: Option<Option<ReasoningEffort>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    result_summary: Option<Option<String>>,
    result_payload: Option<Value>,
    #[serde(default, alias = "error_message", deserialize_with = "deserialize_double_option")]
    last_error: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    linked_task_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    linked_run_id: Option<Option<String>>,
    metadata: Option<Value>,
    #[serde(default, alias = "started_at", deserialize_with = "deserialize_double_option")]
    executed_at: Option<Option<DateTime<Utc>>>,
    #[serde(default, alias = "finished_at", deserialize_with = "deserialize_double_option")]
    completed_at: Option<Option<DateTime<Utc>>>,
    refresh: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct BindTodoWorkspaceRequest {
    #[serde(default, deserialize_with = "deserialize_double_option")]
    workspace_id: Option<Option<String>>,
    working_path: Option<String>,
    workspace_name: Option<String>,
    workspace_description: Option<String>,
    default_isolation: Option<IsolationMode>,
    #[serde(default)]
    default_run_mode: Option<RunMode>,
    antigravity_project_id: Option<String>,
    refresh: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct TodoWorkspaceMutationResponse {
    #[serde(flatten)]
    pub(super) todo: TodoItemWithWorkspace,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) workspace: Option<Workspace>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) normalized_root_path: Option<String>,
    pub(super) workspace_created: bool,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ExecuteTodoRequest {
    #[serde(default)]
    use_mock: bool,
    provider: Option<AgentProvider>,
    model: Option<String>,
    effort: Option<ReasoningEffort>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    workspace_id: Option<Option<String>>,
    working_path: Option<String>,
    workspace_name: Option<String>,
    default_isolation: Option<IsolationMode>,
    #[serde(default)]
    default_run_mode: Option<RunMode>,
    antigravity_project_id: Option<String>,
    refresh: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct ExecuteTodoResponse {
    #[serde(flatten)]
    pub(super) todo: TodoItemWithWorkspace,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) workspace: Option<Workspace>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) normalized_root_path: Option<String>,
    pub(super) workspace_created: bool,
    pub(super) execution: orchestrator::TodoExecResult,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct RunTodoRequest {
    preferred_provider: Option<AgentProvider>,
    model: Option<String>,
    effort: Option<ReasoningEffort>,
    refresh: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct CancelTodoRequest {
    reason: Option<String>,
    refresh: Option<bool>,
}

fn clean_opt_text(val: Option<&str>) -> Option<String> {
    val.map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string)
}

async fn build_binding_for_workspace(
    state: &AppState,
    ws: &Workspace,
    force_refresh: bool,
) -> TodoWorkspaceBinding {
    let session = resolve_antigravity_session_info(state).await;
    let (_available, projects) =
        discover_antigravity_projects_from_ls_with_options(&session, force_refresh).await;
    let evaluated = evaluate_workspace_antigravity_binding(
        ws,
        &projects,
        session.host_project_id.as_deref(),
        session.host_workspace_root.as_deref(),
    );
    TodoWorkspaceBinding::from_workspace_binding(&evaluated)
}

async fn enrich_todo_item(
    state: &AppState,
    item: TodoItem,
    known_workspace: Option<&Workspace>,
    force_refresh: bool,
) -> ApiResult<TodoItemWithWorkspace> {
    let Some(ref ws_id) = item.workspace_id else {
        return Ok(TodoItemWithWorkspace::unbound(item));
    };
    let ws = match known_workspace {
        Some(w) if w.id == *ws_id => w.clone(),
        _ => match state.store.get_workspace(ws_id).await {
            Ok(w) => w,
            Err(LokiroError::NotFound(_)) => return Ok(TodoItemWithWorkspace::unbound(item)),
            Err(err) => return Err(err.into()),
        },
    };
    let binding = build_binding_for_workspace(state, &ws, force_refresh).await;
    Ok(TodoItemWithWorkspace::with_binding(item, binding))
}

async fn enrich_todo_list(
    state: &AppState,
    items: Vec<TodoItem>,
    force_refresh: bool,
) -> ApiResult<Vec<TodoItemWithWorkspace>> {
    if items.is_empty() || items.iter().all(|it| it.workspace_id.is_none()) {
        return Ok(items.into_iter().map(TodoItemWithWorkspace::unbound).collect());
    }

    let session = resolve_antigravity_session_info(state).await;
    let ((_available, projects), workspaces_res) = tokio::join!(
        discover_antigravity_projects_from_ls_with_options(&session, force_refresh),
        state.store.list_workspaces(),
    );
    let workspaces = workspaces_res?;
    let mut bindings_by_ws_id: HashMap<String, TodoWorkspaceBinding> =
        HashMap::with_capacity(workspaces.len());
    for ws in &workspaces {
        let evaluated = evaluate_workspace_antigravity_binding(
            ws,
            &projects,
            session.host_project_id.as_deref(),
            session.host_workspace_root.as_deref(),
        );
        bindings_by_ws_id.insert(ws.id.clone(), TodoWorkspaceBinding::from_workspace_binding(&evaluated));
    }

    Ok(items
        .into_iter()
        .map(|item| {
            let workspace_binding = item
                .workspace_id
                .as_deref()
                .and_then(|id| bindings_by_ws_id.get(id))
                .cloned();
            TodoItemWithWorkspace {
                item,
                workspace_binding,
            }
        })
        .collect())
}

fn build_new_todo_item(req: &CreateTodoRequest, workspace_id: Option<String>) -> ApiResult<TodoItem> {
    let title = req.title.trim();
    if title.is_empty() {
        return Err(LokiroError::Validation("todo title must not be empty".into()).into());
    }
    let now = Utc::now();
    let status = req.status.unwrap_or_else(|| {
        if req.auto_run == Some(true) {
            TodoStatus::Queued
        } else {
            TodoStatus::Pending
        }
    });
    let executed_at = (status == TodoStatus::Running).then_some(now);
    let completed_at = status.is_terminal().then_some(now);

    let mut metadata = req.metadata.clone().unwrap_or_else(|| json!({}));
    if !metadata.is_object() {
        metadata = json!({});
    }
    if let Some(obj) = metadata.as_object_mut() {
        if let Some(auto_run) = req.auto_run {
            obj.insert("auto_run".to_string(), json!(auto_run));
        }
        if let Some(ref payload) = req.event_payload
            && !payload.is_null()
        {
            obj.insert("event_payload".to_string(), payload.clone());
        }
        if let Some(m) = clean_opt_text(req.model.as_deref()) {
            obj.insert("model".to_string(), json!(m));
        }
        if let Some(e) = req.effort {
            obj.insert("effort".to_string(), json!(e.as_str()));
        }
        if let Some(sk) = req.schedule_kind {
            obj.insert("schedule_kind".to_string(), json!(sk.as_str()));
        }
    }

    Ok(TodoItem {
        id: Uuid::new_v4().to_string(),
        workspace_id,
        title: title.to_string(),
        description: req.description.clone().unwrap_or_default(),
        source: clean_opt_text(req.source.as_deref()).unwrap_or_else(|| "manual".to_string()),
        status,
        priority: req.priority.unwrap_or_default(),
        scheduled_at: req.scheduled_at,
        cron_expr: clean_opt_text(req.cron_expr.as_deref()),
        preferred_provider: req.preferred_provider,
        result_summary: clean_opt_text(req.result_summary.as_deref()),
        result_payload: req.result_payload.clone().unwrap_or_else(|| json!({})),
        last_error: clean_opt_text(req.last_error.as_deref()),
        linked_task_id: clean_opt_text(req.linked_task_id.as_deref()),
        linked_run_id: clean_opt_text(req.linked_run_id.as_deref()),
        metadata,
        created_at: now,
        updated_at: now,
        executed_at,
        completed_at,
    })
}

pub(super) async fn list_todos(
    State(state): State<AppState>,
    Query(q): Query<ListTodosQuery>,
) -> ApiResult<Json<Vec<TodoItemWithWorkspace>>> {
    let items = state
        .store
        .list_todos(TodoListFilter {
            workspace_id: q.workspace_id,
            unbound_only: q.unbound_only.unwrap_or(false),
            status: q.status,
            priority: q.priority,
            q: q.q,
            limit: q.limit,
        })
        .await?;
    let enriched = enrich_todo_list(&state, items, q.refresh.unwrap_or(false)).await?;
    Ok(Json(enriched))
}

pub(super) async fn create_todo(
    State(state): State<AppState>,
    Json(req): Json<CreateTodoRequest>,
) -> ApiResult<(StatusCode, Json<TodoWorkspaceMutationResponse>)> {
    if req.title.trim().is_empty() {
        return Err(LokiroError::Validation("todo title must not be empty".into()).into());
    }

    let clean_ws_id = clean_opt_text(req.workspace_id.as_deref());
    let has_working_path = req.working_path.is_some();
    if let Some(ref raw_path) = req.working_path
        && raw_path.trim().is_empty()
    {
        return Err(LokiroError::Validation("working_path must not be empty".into()).into());
    }
    if clean_ws_id.is_some() && has_working_path {
        return Err(LokiroError::Validation(
            "specify either workspace_id or working_path, not both".into(),
        )
        .into());
    }

    let (resolved_ws, workspace_created) = if let Some(ref ws_id) = clean_ws_id {
        (Some(state.store.get_workspace(ws_id).await?), false)
    } else if let Some(ref raw_path) = req.working_path {
        let (ws, created, _normalized) = resolve_or_create_workspace_in_store(
            &state.store,
            raw_path,
            req.workspace_name.as_deref(),
            req.workspace_description.as_deref(),
            req.default_isolation,
            req.default_run_mode,
            req.antigravity_project_id.as_deref(),
        )
        .await?;
        (Some(ws), created)
    } else {
        (None, false)
    };

    let item = build_new_todo_item(&req, resolved_ws.as_ref().map(|w| w.id.clone()))?;
    let saved = state.store.create_todo(item).await?;
    if req.auto_run == Some(true) {
        let _ = state
            .orchestrator_tx
            .send(OrchestratorCommand::DispatchTodo { todo_id: saved.id.clone() })
            .await;
    }
    let enriched = enrich_todo_item(
        &state,
        saved,
        resolved_ws.as_ref(),
        req.refresh.unwrap_or(false),
    )
    .await?;
    let normalized_root_path = enriched
        .workspace_binding
        .as_ref()
        .and_then(|b| b.normalized_root_path.clone());
    Ok((
        StatusCode::CREATED,
        Json(TodoWorkspaceMutationResponse {
            todo: enriched,
            workspace: resolved_ws,
            normalized_root_path,
            workspace_created,
        }),
    ))
}

pub(super) async fn list_workspace_todos(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<ListWorkspaceTodosQuery>,
) -> ApiResult<Json<Vec<TodoItemWithWorkspace>>> {
    let ws = state.store.get_workspace(&id).await?;
    let items = state
        .store
        .list_todos(TodoListFilter {
            workspace_id: Some(ws.id.clone()),
            unbound_only: false,
            status: q.status,
            priority: q.priority,
            q: q.q,
            limit: q.limit,
        })
        .await?;
    if items.is_empty() {
        return Ok(Json(Vec::new()));
    }
    let binding = build_binding_for_workspace(&state, &ws, q.refresh.unwrap_or(false)).await;
    let enriched = items
        .into_iter()
        .map(|item| TodoItemWithWorkspace::with_binding(item, binding.clone()))
        .collect();
    Ok(Json(enriched))
}

pub(super) async fn create_workspace_todo(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<CreateTodoRequest>,
) -> ApiResult<(StatusCode, Json<TodoItemWithWorkspace>)> {
    let ws = state.store.get_workspace(&id).await?;
    if let Some(ref explicit_ws_id) = clean_opt_text(req.workspace_id.as_deref())
        && explicit_ws_id != &ws.id
    {
        return Err(LokiroError::Validation(format!(
            "request workspace_id '{explicit_ws_id}' does not match path workspace '{}'",
            ws.id
        ))
        .into());
    }
    let item = build_new_todo_item(&req, Some(ws.id.clone()))?;
    let saved = state.store.create_todo(item).await?;
    if req.auto_run == Some(true) {
        let _ = state
            .orchestrator_tx
            .send(OrchestratorCommand::DispatchTodo { todo_id: saved.id.clone() })
            .await;
    }
    let enriched =
        enrich_todo_item(&state, saved, Some(&ws), req.refresh.unwrap_or(false)).await?;
    Ok((StatusCode::CREATED, Json(enriched)))
}

pub(super) async fn get_todo(
    State(state): State<AppState>,
    AxumPath(todo_id): AxumPath<String>,
    Query(q): Query<TodoDetailQuery>,
) -> ApiResult<Json<TodoItemWithWorkspace>> {
    let item = state.store.get_todo(&todo_id).await?;
    let enriched = enrich_todo_item(&state, item, None, q.refresh.unwrap_or(false)).await?;
    Ok(Json(enriched))
}

pub(super) async fn update_todo(
    State(state): State<AppState>,
    AxumPath(todo_id): AxumPath<String>,
    Json(req): Json<UpdateTodoRequest>,
) -> ApiResult<Json<TodoItemWithWorkspace>> {
    // Ensure todo exists before resolving/creating any workspace from working_path.
    let existing = state.store.get_todo(&todo_id).await?;

    let mut known_workspace: Option<Workspace> = None;
    let workspace_id_patch = if let Some(ref raw_path) = req.working_path {
        if raw_path.trim().is_empty() {
            return Err(LokiroError::Validation("working_path must not be empty".into()).into());
        }
        if matches!(req.workspace_id, Some(Some(ref ws_id)) if !ws_id.trim().is_empty()) {
            return Err(LokiroError::Validation(
                "specify either workspace_id or working_path, not both".into(),
            )
            .into());
        }
        let (ws, _created, _normalized) = resolve_or_create_workspace_in_store(
            &state.store,
            raw_path,
            req.workspace_name.as_deref(),
            req.workspace_description.as_deref(),
            req.default_isolation,
            req.default_run_mode,
            req.antigravity_project_id.as_deref(),
        )
        .await?;
        let id = ws.id.clone();
        known_workspace = Some(ws);
        Some(Some(id))
    } else {
        req.workspace_id
    };

    let has_meta_extras = req.auto_run.is_some()
        || req.event_payload.is_some()
        || req.model.is_some()
        || req.effort.is_some()
        || req.schedule_kind.is_some();
    let merged_metadata = if req.metadata.is_some() || has_meta_extras {
        let mut meta = req.metadata.unwrap_or_else(|| existing.metadata.clone());
        if !meta.is_object() {
            meta = json!({});
        }
        if let Some(obj) = meta.as_object_mut() {
            if let Some(auto_run) = req.auto_run {
                obj.insert("auto_run".to_string(), json!(auto_run));
            }
            if let Some(payload) = req.event_payload {
                if payload.is_null() {
                    obj.remove("event_payload");
                } else {
                    obj.insert("event_payload".to_string(), payload);
                }
            }
            if let Some(model_opt) = req.model {
                match clean_opt_text(model_opt.as_deref()) {
                    Some(m) => { obj.insert("model".to_string(), json!(m)); }
                    None => { obj.remove("model"); }
                }
            }
            if let Some(effort_opt) = req.effort {
                match effort_opt {
                    Some(e) => { obj.insert("effort".to_string(), json!(e.as_str())); }
                    None => { obj.remove("effort"); }
                }
            }
            if let Some(sk_opt) = req.schedule_kind {
                match sk_opt {
                    Some(sk) => { obj.insert("schedule_kind".to_string(), json!(sk.as_str())); }
                    None => { obj.remove("schedule_kind"); }
                }
            }
        }
        Some(meta)
    } else {
        None
    };

    let patch = TodoUpdatePatch {
        workspace_id: workspace_id_patch,
        title: req.title,
        description: req.description,
        source: req.source,
        status: req.status,
        priority: req.priority,
        scheduled_at: req.scheduled_at,
        cron_expr: req.cron_expr,
        preferred_provider: req.preferred_provider,
        result_summary: req.result_summary,
        result_payload: req.result_payload,
        last_error: req.last_error,
        linked_task_id: req.linked_task_id,
        linked_run_id: req.linked_run_id,
        metadata: merged_metadata,
        executed_at: req.executed_at,
        completed_at: req.completed_at,
    };

    let updated = state.store.update_todo(&todo_id, patch).await?;
    let enriched = enrich_todo_item(
        &state,
        updated,
        known_workspace.as_ref(),
        req.refresh.unwrap_or(false),
    )
    .await?;
    Ok(Json(enriched))
}

pub(super) async fn delete_todo(
    State(state): State<AppState>,
    AxumPath(todo_id): AxumPath<String>,
) -> ApiResult<StatusCode> {
    let _ = state.abort_in_flight_todo(&todo_id).await;
    let _ = state.store.delete_todo(&todo_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn run_todo(
    State(state): State<AppState>,
    AxumPath(todo_id): AxumPath<String>,
    body: Option<Json<RunTodoRequest>>,
) -> ApiResult<Json<TodoItemWithWorkspace>> {
    let req = body.map(|Json(v)| v).unwrap_or_default();
    if state.is_todo_in_flight(&todo_id).await {
        return Err(LokiroError::Conflict(format!("todo '{todo_id}' is already executing")).into());
    }
    let queued = state
        .store
        .mark_todo_queued(
            &todo_id,
            req.preferred_provider,
            req.model.as_deref(),
            req.effort,
        )
        .await?;
    let _ = state
        .orchestrator_tx
        .send(OrchestratorCommand::DispatchTodo { todo_id: queued.id.clone() })
        .await;
    let enriched = enrich_todo_item(&state, queued, None, req.refresh.unwrap_or(false)).await?;
    Ok(Json(enriched))
}

pub(super) async fn cancel_todo(
    State(state): State<AppState>,
    AxumPath(todo_id): AxumPath<String>,
    body: Option<Json<CancelTodoRequest>>,
) -> ApiResult<Json<TodoItemWithWorkspace>> {
    let req = body.map(|Json(v)| v).unwrap_or_default();
    let cancelled = state
        .store
        .cancel_todo(&todo_id, req.reason.as_deref())
        .await?;
    let _ = state.abort_in_flight_todo(&todo_id).await;
    let _ = state
        .orchestrator_tx
        .send(OrchestratorCommand::CancelTodo { todo_id: cancelled.id.clone() })
        .await;
    let enriched = enrich_todo_item(&state, cancelled, None, req.refresh.unwrap_or(false)).await?;
    Ok(Json(enriched))
}

pub(super) async fn bind_todo_workspace(
    State(state): State<AppState>,
    AxumPath(todo_id): AxumPath<String>,
    Json(req): Json<BindTodoWorkspaceRequest>,
) -> ApiResult<Json<TodoWorkspaceMutationResponse>> {
    // Ensure todo exists before mutating or creating workspaces.
    let _existing = state.store.get_todo(&todo_id).await?;

    let (target_workspace, workspace_created) = if let Some(ref raw_path) = req.working_path {
        if raw_path.trim().is_empty() {
            return Err(LokiroError::Validation("working_path must not be empty".into()).into());
        }
        if matches!(req.workspace_id, Some(Some(ref ws_id)) if !ws_id.trim().is_empty()) {
            return Err(LokiroError::Validation(
                "specify either workspace_id or working_path, not both".into(),
            )
            .into());
        }
        let (ws, created, _normalized) = resolve_or_create_workspace_in_store(
            &state.store,
            raw_path,
            req.workspace_name.as_deref(),
            req.workspace_description.as_deref(),
            req.default_isolation,
            req.default_run_mode,
            req.antigravity_project_id.as_deref(),
        )
        .await?;
        (Some(ws), created)
    } else if let Some(ws_opt) = req.workspace_id {
        match clean_opt_text(ws_opt.as_deref()) {
            Some(ws_id) => (Some(state.store.get_workspace(&ws_id).await?), false),
            None => (None, false),
        }
    } else {
        return Err(LokiroError::Validation(
            "provide workspace_id (or null to unbind) or working_path".into(),
        )
        .into());
    };

    let updated = state
        .store
        .bind_todo_workspace(&todo_id, target_workspace.as_ref().map(|w| w.id.as_str()))
        .await?;
    let enriched = enrich_todo_item(
        &state,
        updated,
        target_workspace.as_ref(),
        req.refresh.unwrap_or(false),
    )
    .await?;
    let normalized_root_path = enriched
        .workspace_binding
        .as_ref()
        .and_then(|b| b.normalized_root_path.clone());
    Ok(Json(TodoWorkspaceMutationResponse {
        todo: enriched,
        workspace: target_workspace,
        normalized_root_path,
        workspace_created,
    }))
}

pub(super) async fn execute_todo(
    State(state): State<AppState>,
    AxumPath(todo_id): AxumPath<String>,
    body: Option<Json<ExecuteTodoRequest>>,
) -> ApiResult<Json<ExecuteTodoResponse>> {
    let req = body.map(|Json(v)| v).unwrap_or_default();

    let workspace_target_override = if let Some(raw_path) = req.working_path {
        if raw_path.trim().is_empty() {
            return Err(LokiroError::Validation("working_path must not be empty".into()).into());
        }
        if matches!(req.workspace_id, Some(Some(ref ws_id)) if !ws_id.trim().is_empty()) {
            return Err(LokiroError::Validation(
                "specify either workspace_id or working_path, not both".into(),
            )
            .into());
        }
        Some(orchestrator::TodoWorkspaceTarget::WorkingPath {
            path: raw_path,
            name: req.workspace_name,
            default_isolation: req.default_isolation,
            default_run_mode: req.default_run_mode,
            antigravity_project_id: req.antigravity_project_id,
        })
    } else {
        req.workspace_id.map(|ws_opt| match clean_opt_text(ws_opt.as_deref()) {
            Some(ws_id) => orchestrator::TodoWorkspaceTarget::WorkspaceId(ws_id),
            None => orchestrator::TodoWorkspaceTarget::Unbound,
        })
    };

    let model_override = if req.provider.is_some() || req.model.is_some() || req.effort.is_some() {
        Some(OrchestratorModelOverride {
            provider: req.provider,
            model: clean_opt_text(req.model.as_deref()),
            effort: req.effort,
        })
    } else {
        None
    };

    let (updated_item, execution) = orchestrator::execute_persisted_todo(
        &state,
        &todo_id,
        orchestrator::ExecutePersistedTodoOptions {
            workspace_target_override,
            model_override,
            use_mock: req.use_mock,
            skip_window_lock: false,
        },
    )
    .await?;

    let resolved_ws = match updated_item.workspace_id.as_deref() {
        Some(ws_id) => state.store.get_workspace(ws_id).await.ok(),
        None => None,
    };
    let enriched = enrich_todo_item(
        &state,
        updated_item,
        resolved_ws.as_ref(),
        req.refresh.unwrap_or(false),
    )
    .await?;
    let normalized_root_path = execution
        .normalized_root_path
        .clone()
        .or_else(|| {
            enriched
                .workspace_binding
                .as_ref()
                .and_then(|b| b.normalized_root_path.clone())
        });
    let workspace_created = execution.workspace_created;

    Ok(Json(ExecuteTodoResponse {
        todo: enriched,
        workspace: resolved_ws,
        normalized_root_path,
        workspace_created,
        execution,
    }))
}
