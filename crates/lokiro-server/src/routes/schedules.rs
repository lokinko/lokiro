use super::*;

// =============================================================================
// Task Schedules & Priority Queue Endpoints
// =============================================================================

#[derive(Debug, Default, Deserialize)]
pub(super) struct WorkspaceSchedulesQuery {
    enabled_only: Option<bool>,
}

pub(super) async fn list_workspace_schedules(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<WorkspaceSchedulesQuery>,
) -> ApiResult<Json<Vec<orchestrator::ScheduledTaskItem>>> {
    let _ = state.store.get_workspace(&id).await?;
    let items = orchestrator::list_workspace_scheduled_tasks(
        &state.store,
        &id,
        q.enabled_only.unwrap_or(false),
    )
    .await?;
    Ok(Json(items))
}

pub(super) async fn get_task_schedule_handler(
    State(state): State<AppState>,
    AxumPath(task_id): AxumPath<String>,
) -> ApiResult<Json<orchestrator::ScheduledTaskItem>> {
    let task = state.store.get_task(&task_id).await?;
    let schedule = orchestrator::read_task_schedule(&task)
        .ok_or_else(|| LokiroError::NotFound(format!("task '{task_id}' has no configured schedule")))?;
    let priority_level = orchestrator::task_priority_level(&task);
    Ok(Json(orchestrator::ScheduledTaskItem {
        task_id: task.id,
        workspace_id: task.workspace_id,
        title: task.title,
        status: task.status,
        priority: task.priority,
        priority_level,
        schedule,
    }))
}

#[derive(Debug, Deserialize)]
pub(super) struct UpsertTaskScheduleRequest {
    #[serde(default = "default_true")]
    enabled: bool,
    kind: orchestrator::ScheduleKind,
    cron_expr: Option<String>,
    interval_seconds: Option<u64>,
    #[serde(default, deserialize_with = "orchestrator::deserialize_optional_datetime")]
    run_at: Option<DateTime<Utc>>,
    timezone: Option<String>,
    run_mode: Option<RunMode>,
    dispatch_mode: Option<orchestrator::ScheduleDispatchMode>,
    max_runs: Option<u64>,
    #[serde(default)]
    reset_stats: bool,
    actor: Option<String>,
}

pub(super) async fn upsert_task_schedule_handler(
    State(state): State<AppState>,
    AxumPath(task_id): AxumPath<String>,
    Json(req): Json<UpsertTaskScheduleRequest>,
) -> ApiResult<Json<orchestrator::ScheduledTaskItem>> {
    let actor = req
        .actor
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("human_director");
    let item = orchestrator::upsert_task_schedule(
        &state,
        &task_id,
        orchestrator::ScheduleSpecInput {
            enabled: req.enabled,
            kind: req.kind,
            cron_expr: req.cron_expr,
            interval_seconds: req.interval_seconds,
            run_at: req.run_at,
            timezone: req.timezone,
            run_mode: req.run_mode,
            dispatch_mode: req.dispatch_mode,
            max_runs: req.max_runs,
            reset_stats: req.reset_stats,
        },
        actor,
        Utc::now(),
    )
    .await?;
    Ok(Json(item))
}

pub(super) async fn delete_task_schedule_handler(
    State(state): State<AppState>,
    AxumPath(task_id): AxumPath<String>,
) -> ApiResult<StatusCode> {
    orchestrator::delete_task_schedule(&state, &task_id, "human_director").await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct TriggerScheduleRequest {
    actor: Option<String>,
}

pub(super) async fn trigger_task_schedule_handler(
    State(state): State<AppState>,
    AxumPath(task_id): AxumPath<String>,
    body: axum::body::Bytes,
) -> ApiResult<Json<orchestrator::TriggerScheduleOutcome>> {
    let req = if body.iter().all(|b| b.is_ascii_whitespace()) {
        TriggerScheduleRequest::default()
    } else {
        serde_json::from_slice::<TriggerScheduleRequest>(&body)
            .map_err(|err| LokiroError::Validation(format!("invalid trigger request payload: {err}")))?
    };
    let actor = req
        .actor
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("human_director");
    let outcome = orchestrator::trigger_scheduled_task_now(&state, &task_id, actor, Utc::now()).await?;
    Ok(Json(outcome))
}

#[derive(Debug, Deserialize)]
pub(super) struct ValidateScheduleRequest {
    kind: orchestrator::ScheduleKind,
    cron_expr: Option<String>,
    interval_seconds: Option<u64>,
    run_at: Option<String>,
    timezone: Option<String>,
    max_runs: Option<u64>,
    from: Option<String>,
    count: Option<usize>,
}

fn parse_optional_rfc3339(raw: Option<&str>, field_name: &str) -> Result<Option<DateTime<Utc>>, String> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    DateTime::parse_from_rfc3339(s)
        .map(|dt| Some(dt.with_timezone(&Utc)))
        .map_err(|err| format!("invalid RFC3339 UTC timestamp in '{field_name}': {err}"))
}

pub(super) async fn validate_schedule_handler(
    Json(req): Json<ValidateScheduleRequest>,
) -> ApiResult<Json<orchestrator::ScheduleValidationResult>> {
    let fallback_tz = req
        .timezone
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("UTC")
        .to_string();

    let run_at = match parse_optional_rfc3339(req.run_at.as_deref(), "run_at") {
        Ok(dt) => dt,
        Err(err) => {
            return Ok(Json(orchestrator::ScheduleValidationResult {
                valid: false,
                timezone: fallback_tz,
                next_runs: Vec::new(),
                error: Some(err),
            }));
        }
    };
    let from = match parse_optional_rfc3339(req.from.as_deref(), "from") {
        Ok(dt) => dt,
        Err(err) => {
            return Ok(Json(orchestrator::ScheduleValidationResult {
                valid: false,
                timezone: fallback_tz,
                next_runs: Vec::new(),
                error: Some(err),
            }));
        }
    };

    let reference = from.unwrap_or_else(Utc::now);
    let count = req.count.unwrap_or(orchestrator::DEFAULT_VALIDATE_PREVIEW_COUNT);
    match orchestrator::validate_schedule_spec(&orchestrator::ScheduleValidationInput {
        kind: req.kind,
        cron_expr: req.cron_expr.as_deref(),
        interval_seconds: req.interval_seconds,
        run_at,
        timezone: req.timezone.as_deref(),
        max_runs: req.max_runs,
        reference,
        preview_count: count,
    }) {
        Ok((timezone, next_runs)) => Ok(Json(orchestrator::ScheduleValidationResult {
            valid: true,
            timezone,
            next_runs,
            error: None,
        })),
        Err(err) => Ok(Json(orchestrator::ScheduleValidationResult {
            valid: false,
            timezone: fallback_tz,
            next_runs: Vec::new(),
            error: Some(err.to_string()),
        })),
    }
}
