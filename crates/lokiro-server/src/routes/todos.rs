use super::*;

// =============================================================================
// To-Do List Intake, Persistence, Auto-Execution & Result Return API
// =============================================================================

#[derive(Debug, Default, Deserialize)]
pub(super) struct ListTodosQuery {
    workspace_id: Option<String>,
    status: Option<TodoStatus>,
    priority: Option<TodoPriority>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub(super) struct CreateTodoRequest {
    title: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    workspace_id: Option<String>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    event_payload: Option<Value>,
    #[serde(default)]
    priority: Option<TodoPriority>,
    #[serde(default = "default_true")]
    auto_run: bool,
    #[serde(default)]
    preferred_provider: Option<AgentProvider>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<ReasoningEffort>,
    #[serde(default)]
    schedule_kind: Option<TodoScheduleKind>,
    #[serde(default)]
    cron_expr: Option<String>,
    #[serde(default)]
    next_run_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct UpdateTodoRequest {
    title: Option<String>,
    description: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    workspace_id: Option<Option<String>>,
    source: Option<String>,
    event_payload: Option<Value>,
    status: Option<TodoStatus>,
    priority: Option<TodoPriority>,
    auto_run: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    preferred_provider: Option<Option<AgentProvider>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    model: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    effort: Option<Option<ReasoningEffort>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    schedule_kind: Option<Option<TodoScheduleKind>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    cron_expr: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    next_run_at: Option<Option<DateTime<Utc>>>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct RunTodoRequest {
    preferred_provider: Option<AgentProvider>,
    model: Option<String>,
    effort: Option<ReasoningEffort>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct CancelTodoRequest {
    reason: Option<String>,
}

pub(super) async fn list_todos(
    State(state): State<AppState>,
    Query(q): Query<ListTodosQuery>,
) -> ApiResult<Json<Vec<TodoItem>>> {
    let items = state
        .store
        .list_todos(TodoListFilter {
            workspace_id: q.workspace_id,
            status: q.status,
            priority: q.priority,
            limit: q.limit,
        })
        .await?;
    Ok(Json(items))
}

pub(super) async fn create_todo(
    State(state): State<AppState>,
    Json(req): Json<CreateTodoRequest>,
) -> ApiResult<(StatusCode, Json<TodoItem>)> {
    let title = req.title.trim().to_string();
    if title.is_empty() {
        return Err(LokiroError::Validation("todo title must not be empty".into()).into());
    }

    let workspace_id = req
        .workspace_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    if let Some(ref ws_id) = workspace_id {
        let _ = state.store.get_workspace(ws_id).await?;
    }

    let now = Utc::now();
    let initial_status = if req.auto_run { TodoStatus::Queued } else { TodoStatus::Pending };
    let todo = TodoItem {
        id: Uuid::new_v4().to_string(),
        workspace_id,
        title,
        description: req.description.unwrap_or_default(),
        source: req
            .source
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("manual")
            .to_string(),
        event_payload: req.event_payload.unwrap_or_else(|| json!({})),
        status: initial_status,
        priority: req.priority.unwrap_or_default(),
        auto_run: req.auto_run,
        preferred_provider: req.preferred_provider,
        model: req.model.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string),
        effort: req.effort,
        schedule_kind: req.schedule_kind,
        cron_expr: req.cron_expr.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string),
        next_run_at: req.next_run_at,
        last_scheduled_at: None,
        result_summary: None,
        result_payload: json!({}),
        error_message: None,
        conversation_id: None,
        started_at: None,
        finished_at: None,
        created_at: now,
        updated_at: now,
    };

    let created = state.store.create_todo(todo, "human_director").await?;
    if created.auto_run {
        let _ = state
            .orchestrator_tx
            .send(OrchestratorCommand::DispatchTodo { todo_id: created.id.clone() })
            .await;
    }

    Ok((StatusCode::CREATED, Json(created)))
}

pub(super) async fn get_todo(
    State(state): State<AppState>,
    AxumPath(todo_id): AxumPath<String>,
) -> ApiResult<Json<TodoItem>> {
    Ok(Json(state.store.get_todo(&todo_id).await?))
}

pub(super) async fn update_todo(
    State(state): State<AppState>,
    AxumPath(todo_id): AxumPath<String>,
    Json(req): Json<UpdateTodoRequest>,
) -> ApiResult<Json<TodoItem>> {
    if let Some(Some(ref ws_id)) = req.workspace_id {
        let trimmed = ws_id.trim();
        if !trimmed.is_empty() {
            let _ = state.store.get_workspace(trimmed).await?;
        }
    }

    let updated = state
        .store
        .update_todo(
            &todo_id,
            TodoUpdatePatch {
                workspace_id: req.workspace_id,
                title: req.title,
                description: req.description,
                source: req.source,
                event_payload: req.event_payload,
                status: req.status,
                priority: req.priority,
                auto_run: req.auto_run,
                preferred_provider: req.preferred_provider,
                model: req.model,
                effort: req.effort,
                schedule_kind: req.schedule_kind,
                cron_expr: req.cron_expr,
                next_run_at: req.next_run_at,
                ..Default::default()
            },
            "human_director",
        )
        .await?;
    Ok(Json(updated))
}

pub(super) async fn delete_todo(
    State(state): State<AppState>,
    AxumPath(todo_id): AxumPath<String>,
) -> ApiResult<StatusCode> {
    let _ = state.abort_in_flight_todo(&todo_id).await;
    let _ = state.store.delete_todo(&todo_id, "human_director").await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn run_todo(
    State(state): State<AppState>,
    AxumPath(todo_id): AxumPath<String>,
    body: Option<Json<RunTodoRequest>>,
) -> ApiResult<Json<TodoItem>> {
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
            "human_director",
        )
        .await?;
    let _ = state
        .orchestrator_tx
        .send(OrchestratorCommand::DispatchTodo { todo_id: queued.id.clone() })
        .await;
    Ok(Json(queued))
}

pub(super) async fn cancel_todo(
    State(state): State<AppState>,
    AxumPath(todo_id): AxumPath<String>,
    body: Option<Json<CancelTodoRequest>>,
) -> ApiResult<Json<TodoItem>> {
    let req = body.map(|Json(v)| v).unwrap_or_default();
    let cancelled = state
        .store
        .cancel_todo(&todo_id, req.reason.as_deref(), "human_director")
        .await?;
    let _ = state.abort_in_flight_todo(&todo_id).await;
    let _ = state
        .orchestrator_tx
        .send(OrchestratorCommand::CancelTodo { todo_id: cancelled.id.clone() })
        .await;
    Ok(Json(cancelled))
}
