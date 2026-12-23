use super::*;

const INHERITED_DECOMPOSE_METADATA_KEYS: &[&str] = &[
    "priority_level",
    "model",
    "effort",
    "connector_profile_id",
    "runtime_hint",
    "shared_conversation",
    "shared_conversation_mode",
    "subagent_assist",
    "subagent_max_parallel",
    "subagent_allow_write",
    "subagent_model",
    "subagent_policy",
];

#[derive(Debug, Clone, serde::Serialize)]
pub struct DecomposeTaskOutcome { pub parent_task_id: String, pub created_tasks: Vec<TaskNode>, pub created_edges: Vec<TaskEdge>, pub remaining_child_slots: usize, pub summary: String }

#[derive(Debug, Clone, serde::Serialize)]
pub struct BatchDecomposeItemOutcome {
    pub task_id: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub outcome: Option<DecomposeTaskOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub error: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct BatchDecomposeOutcome { pub workspace_id: String, pub total_requested: usize, pub succeeded: usize, pub failed: usize, pub results: Vec<BatchDecomposeItemOutcome> }

#[derive(Debug, serde::Deserialize)]
pub(super) struct PlannedSubtaskSpec {
    pub(super) title: String,
    #[serde(default)] pub(super) description: String,
    #[serde(default)] pub(super) write_scope: Vec<String>,
    #[serde(default)] pub(super) read_scope: Vec<String>,
    #[serde(default)] pub(super) isolation_mode: Option<IsolationMode>,
    #[serde(default)] pub(super) priority: Option<i32>,
}

#[derive(Debug, serde::Deserialize)]
pub(super) struct PlannedSubtasksEnvelope { pub(super) subtasks: Vec<PlannedSubtaskSpec> }

pub(super) fn parse_planned_subtasks(raw: &str) -> Vec<PlannedSubtaskSpec> {
    let trimmed = raw.trim();
    if let Ok(env) = serde_json::from_str::<PlannedSubtasksEnvelope>(trimmed) { return env.subtasks; }
    if let Ok(arr) = serde_json::from_str::<Vec<PlannedSubtaskSpec>>(trimmed) { return arr; }
    if let Some(start) = trimmed.find('{') && let Some(end) = trimmed.rfind('}')
        && end > start
        && let Ok(env) = serde_json::from_str::<PlannedSubtasksEnvelope>(&trimmed[start..=end])
    { return env.subtasks; }
    if let Some(start) = trimmed.find('[') && let Some(end) = trimmed.rfind(']')
        && end > start
        && let Ok(arr) = serde_json::from_str::<Vec<PlannedSubtaskSpec>>(&trimmed[start..=end])
    { return arr; }
    Vec::new()
}

/// Performs Stage 1 Top-Down understanding & decomposition in parallel across all Human-created
/// nodes reachable from `entry_task_ids`, replanning incrementally and pipelining ready subtask
/// execution as soon as each branch finishes decomposing.
pub async fn run_top_down_decompose_phase(state: &AppState, run_id: &str, use_mock: bool) -> LokiroResult<usize> {
    let run = state.store.get_run(run_id).await?;
    let ws_id = run.workspace_id.clone();
    let run_override = run_model_override(&state.store, run_id).await;
    let mode = if use_mock { RunDispatchMode::Mock } else { RunDispatchMode::Live };
    let _ = ensure_run_runtime_state(&state.store, run_id, &ws_id, mode).await;
    let _ = state.store.set_run_decomposing(run_id, true).await;

    let res =
        run_top_down_decompose_phase_inner(state, &run, &ws_id, use_mock, run_override).await;

    let _ = state.store.set_run_decomposing(run_id, false).await;

    if let Err(ref err) = res {
        let _ = state.store.append_audit_event(&ws_id, Some(run_id), None, None, "run.decomposing_completed", "system", json!({ "created_subtasks": 0, "error": err.to_string() })).await;
    }

    res
}

pub(super) async fn run_top_down_decompose_phase_inner(
    state: &AppState, run: &lokiro_core::WorkflowRun, ws_id: &str, use_mock: bool, run_override: Option<OrchestratorModelOverride>,
) -> LokiroResult<usize> {
    let run_id = run.id.as_str();
    let exec_mode = resolve_run_execution_mode(state, ws_id, run_id).await;
    let is_sequential = exec_mode.is_sequential_single_window();
    let _ = state.store.append_audit_event(
        ws_id, Some(run_id), None, None, "run.decomposing_started", "system",
        json!({
            "entry_task_ids": run.compiled_plan.entry_task_ids,
            "mode": if use_mock { "mock" } else { "live" },
            "parallel": !is_sequential,
            "execution_mode": exec_mode,
        }),
    ).await;

    let all_tasks = state.store.list_tasks(ws_id, None).await?;
    let all_edges = state.store.list_edges(ws_id).await?;
    let task_by_id: HashMap<&str, &TaskNode> =
        all_tasks.iter().map(|t| (t.id.as_str(), t)).collect();

    struct DecomposeTarget { task_id: String, requested: Option<usize>, hint: Option<String> }

    let mut queue: VecDeque<String> = run.compiled_plan.entry_task_ids.iter().cloned().collect();
    let mut visited: HashSet<String> = HashSet::new();
    let mut parent_hints: HashMap<String, String> = HashMap::new();
    let mut targets: Vec<DecomposeTarget> = Vec::new();

    while let Some(node_id) = queue.pop_front() {
        if !visited.insert(node_id.clone()) { continue; }
        let Some(&node) = task_by_id.get(node_id.as_str()) else { continue; };
        if node.status == TaskStatus::Cancelled || node.created_by_type != TaskAuthorType::Human { continue; }

        let mut child_ids: Vec<String> = all_tasks.iter().filter(|t| {
                t.parent_task_id.as_deref() == Some(node.id.as_str())
                    && t.status != TaskStatus::Cancelled
            }).map(|t| t.id.clone()).collect();
        for edge in &all_edges {
            if edge.from_task_id == node.id
                && task_by_id.get(edge.to_task_id.as_str()).is_some_and(|t| t.status != TaskStatus::Cancelled)
                && !child_ids.contains(&edge.to_task_id)
            { child_ids.push(edge.to_task_id.clone()); }
        }

        let has_agent_child = child_ids.iter().any(|cid| { task_by_id.get(cid.as_str()).is_some_and(|c| c.created_by_type == TaskAuthorType::Agent) });
        let parent_ctx = parent_hints.get(&node.id).cloned();

        for cid in &child_ids {
            if let Some(child) = task_by_id.get(cid.as_str())
                && child.created_by_type == TaskAuthorType::Human
            {
                let combined_hint = match &parent_ctx { Some(p) => format!("{p} -> Human task '{}' ({})", node.title, node.description), None => format!("Top goal '{}' ({})", node.title, node.description) };
                parent_hints.entry(child.id.clone()).or_insert(combined_hint);
                queue.push_back(child.id.clone());
            }
        }

        if child_ids.len() >= MAX_CHILDREN_PER_PARENT
            || has_agent_child
            || node.status == TaskStatus::Done
        { continue; }

        if child_ids.is_empty() {
            targets.push(DecomposeTarget { task_id: node.id.clone(), requested: if use_mock { Some(2) } else { None }, hint: parent_ctx });
        } else if !use_mock {
            let existing_list: Vec<String> = child_ids.iter().filter_map(|cid| task_by_id.get(cid.as_str()).map(|t| format!("- {}", t.title))).collect();
            let supplement_hint = format!(
                "{}Existing human child tasks:\n{}\nOnly add new child cases (<= {} total) if a critical sub-problem is missing; otherwise return {{\"subtasks\": []}} and summarize how the parent goal breaks down.",
                parent_ctx.as_ref().map(|p| format!("Parent understanding: {p}\n")).unwrap_or_default(), existing_list.join("\n"), MAX_CHILDREN_PER_PARENT,
            );
            targets.push(DecomposeTarget { task_id: node.id.clone(), requested: None, hint: Some(supplement_hint) });
        }
    }

    if targets.is_empty() {
        let _ = state.store.append_audit_event(ws_id, Some(run_id), None, None, "run.decomposing_completed", "system", json!({ "created_subtasks": 0 })).await;
        return Ok(0);
    }

    let mut still_decomposing: HashSet<String> =
        targets.iter().map(|t| t.task_id.clone()).collect();

    // Pre-create durable Pending RuntimeJobs for every decomposition target before spawning workers
    // so crash recovery sees all in-flight targets even if the process terminates before spawn.
    let mut queued_targets: Vec<(DecomposeTarget, String)> = Vec::with_capacity(targets.len());
    for target in targets {
        let job = state.store.create_runtime_job(RuntimeJob {
                id: String::new(), workspace_id: ws_id.to_string(), run_id: Some(run_id.to_string()), task_id: target.task_id.clone(), job_kind: RuntimeJobKind::Decompose,
                status: RuntimeJobStatus::Pending, provider: run_override.as_ref().and_then(|o| o.provider), transport: None, agent_id: None, conversation_id: None,
                model: run_override.as_ref().and_then(|o| o.model.clone()), effort: run_override.as_ref().and_then(|o| o.effort), attempt_count: 1, last_error: None,
                payload_json: json!({ "requested_count": target.requested, "hint": target.hint, "use_mock": use_mock }), started_at: Utc::now(), updated_at: Utc::now(), finished_at: None,
            }).await?;
        queued_targets.push((target, job.id));
    }

    // Immediately block decomposing nodes (and their ancestors).
    // In parallel mode, also pipeline-dispatch any already-ready leaves at t=0;
    // in sequential_single_window mode, strictly defer leaf dispatch until all decomposition completes
    // so decomposition and execution share one conversation window without concurrent windows.
    let _ = state.store.replan_run_preserving_progress(run_id, run.compiled_plan.clone(), &still_decomposing).await;
    if !is_sequential {
        if use_mock { let _ = dispatch_mock_run(state, run_id).await; } else { let _ = dispatch_live_run(state, run_id).await; }
    }

    let mut total_created = 0usize;
    if is_sequential {
        let sem = Arc::new(Semaphore::new(1));
        for (target, job_id) in queued_targets {
            let _permit = sem.acquire().await;
            if let Ok(latest_run) = state.store.get_run(run_id).await
                && !matches!(latest_run.status, lokiro_core::RunStatus::Running | lokiro_core::RunStatus::WaitingApproval)
            {
                let _ = state.store.finish_runtime_job(&job_id, RuntimeJobStatus::Cancelled, Some("run terminated during sequential decompose")).await;
                break;
            }
            let dec_res = decompose_task_top_down_in_run(
                state, ws_id, Some(run_id), &target.task_id, target.requested, target.hint.as_deref(), use_mock, run_override.as_ref(), Some(job_id),
            ).await;
            still_decomposing.remove(&target.task_id);
            match dec_res {
                Ok(outcome) => { total_created += outcome.created_tasks.len(); }
                Err(err) => { tracing::warn!(run_id = %run_id, task_id = %target.task_id, error = %err, "sequential top-down decompose skipped"); }
            }
            let tasks = state.store.list_tasks(ws_id, None).await?;
            let edges = state.store.list_edges(ws_id).await?;
            let docs = state.store.list_context_docs(ws_id).await?;
            let new_plan = compile_workflow_with_docs(
                &tasks, &edges, &docs, &run.compiled_plan.entry_task_ids, &CompileOptions { entry_task_ids: run.compiled_plan.entry_task_ids.clone(), include_pinned_context: true },
            )?;
            let _ = state.store.replan_run_preserving_progress(run_id, new_plan, &still_decomposing).await;
        }
    } else {
        let sem = Arc::new(Semaphore::new(max_parallel_decomposes_from_env()));
        let mut join_set: JoinSet<(String, LokiroResult<DecomposeTaskOutcome>)> = JoinSet::new();

        for (target, job_id) in queued_targets {
            let sem_c = Arc::clone(&sem);
            let state_c = state.clone();
            let ws_id_c = ws_id.to_string();
            let run_id_c = run_id.to_string();
            let override_c = run_override.clone();

            join_set.spawn(async move {
                let _permit = sem_c.acquire_owned().await;
                let res = decompose_task_top_down_in_run(&state_c, &ws_id_c, Some(&run_id_c), &target.task_id, target.requested, target.hint.as_deref(), use_mock, override_c.as_ref(), Some(job_id)).await;
                (target.task_id, res)
            });
        }

        while let Some(join_res) = join_set.join_next().await {
            match join_res {
                Ok((tid, dec_res)) => {
                    still_decomposing.remove(&tid);
                    match dec_res {
                        Ok(outcome) => { total_created += outcome.created_tasks.len(); }
                        Err(err) => { tracing::warn!(run_id = %run_id, task_id = %tid, error = %err, "parallel top-down decompose skipped"); }
                    }

                    // Stop replanning/dispatching if the run was cancelled or terminated mid-decompose.
                    if let Ok(latest_run) = state.store.get_run(run_id).await
                        && !matches!(latest_run.status, lokiro_core::RunStatus::Running | lokiro_core::RunStatus::WaitingApproval)
                    { join_set.abort_all(); break; }

                    // Incrementally recompile and dispatch newly ready subtasks without waiting for slower branches.
                    let tasks = state.store.list_tasks(ws_id, None).await?;
                    let edges = state.store.list_edges(ws_id).await?;
                    let docs = state.store.list_context_docs(ws_id).await?;
                    let new_plan = compile_workflow_with_docs(
                        &tasks, &edges, &docs, &run.compiled_plan.entry_task_ids, &CompileOptions { entry_task_ids: run.compiled_plan.entry_task_ids.clone(), include_pinned_context: true },
                    )?;
                    let _ = state.store.replan_run_preserving_progress(run_id, new_plan, &still_decomposing).await;
                    if use_mock { let _ = dispatch_mock_run(state, run_id).await; } else { let _ = dispatch_live_run(state, run_id).await; }
                }
                Err(join_err) => { tracing::warn!(run_id = %run_id, error = %join_err, "decompose task join error"); }
            }
        }
    }

    let _ = state.store.set_run_decomposing(run_id, false).await;

    let _ = state.store.advance_run(run_id).await;
    let _ = state.store.append_audit_event(ws_id, Some(run_id), None, None, "run.decomposing_completed", "system", json!({ "created_subtasks": total_created })).await;

    if use_mock { let _ = dispatch_mock_run(state, run_id).await; } else { let _ = dispatch_live_run(state, run_id).await; }

    Ok(total_created)
}

/// Performs Top-Down planning & decomposition on a human-defined task node, creating up to
/// [`MAX_CHILDREN_PER_PARENT`] (3) agent-authored child cases one layer below the parent.
pub async fn decompose_task_top_down(
    state: &AppState, workspace_id: &str, parent_task_id: &str, requested_count: Option<usize>, hint: Option<&str>, use_mock: bool, override_cfg: Option<&OrchestratorModelOverride>,
) -> LokiroResult<DecomposeTaskOutcome> { decompose_task_top_down_in_run(state, workspace_id, None, parent_task_id, requested_count, hint, use_mock, override_cfg, None).await }

/// Decomposes multiple human-created tasks concurrently (up to `MAX_PARALLEL_DECOMPOSES`).
#[allow(clippy::too_many_arguments)]
pub async fn decompose_tasks_batch(
    state: &AppState, workspace_id: &str, task_ids: &[String], max_subtasks: Option<usize>, hint: Option<&str>, use_mock: bool, override_cfg: Option<&OrchestratorModelOverride>, max_parallel: Option<usize>,
) -> LokiroResult<BatchDecomposeOutcome> {
    let _ = state.store.get_workspace(workspace_id).await?;
    let mut unique_ids = Vec::new();
    let mut seen = HashSet::new();
    for tid in task_ids { let clean = tid.trim(); if !clean.is_empty() && seen.insert(clean.to_string()) { unique_ids.push(clean.to_string()); } }

    let total_requested = unique_ids.len();
    let max_cap = max_parallel_decomposes_from_env();
    let concurrency = max_parallel.unwrap_or(max_cap).clamp(1, max_cap);
    let sem = Arc::new(Semaphore::new(concurrency));
    let mut join_set: JoinSet<(usize, String, LokiroResult<DecomposeTaskOutcome>)> = JoinSet::new();

    for (idx, tid) in unique_ids.into_iter().enumerate() {
        let sem_c = Arc::clone(&sem);
        let state_c = state.clone();
        let ws_c = workspace_id.to_string();
        let hint_c = hint.map(ToString::to_string);
        let override_c = override_cfg.cloned();
        join_set.spawn(async move {
            let _permit = sem_c.acquire_owned().await;
            let res = decompose_task_top_down(&state_c, &ws_c, &tid, max_subtasks, hint_c.as_deref(), use_mock, override_c.as_ref()).await;
            (idx, tid, res)
        });
    }

    let mut ordered: Vec<(usize, BatchDecomposeItemOutcome)> = Vec::with_capacity(total_requested);
    let mut succeeded = 0usize;
    let mut failed = 0usize;
    while let Some(joined) = join_set.join_next().await {
        match joined {
            Ok((idx, tid, Ok(outcome))) => {
                succeeded += 1;
                ordered.push((idx, BatchDecomposeItemOutcome { task_id: tid, status: "succeeded".to_string(), outcome: Some(outcome), error: None }));
            }
            Ok((idx, tid, Err(err))) => {
                failed += 1;
                ordered.push((idx, BatchDecomposeItemOutcome { task_id: tid, status: "failed".to_string(), outcome: None, error: Some(err.to_string()) }));
            }
            Err(join_err) => {
                failed += 1;
                ordered.push((usize::MAX, BatchDecomposeItemOutcome { task_id: String::new(), status: "failed".to_string(), outcome: None, error: Some(join_err.to_string()), }));
            }
        }
    }
    ordered.sort_by_key(|(idx, _)| *idx);
    let results = ordered.into_iter().map(|(_, item)| item).collect();

    Ok(BatchDecomposeOutcome { workspace_id: workspace_id.to_string(), total_requested, succeeded, failed, results })
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn decompose_task_top_down_in_run(
    state: &AppState, workspace_id: &str, run_id: Option<&str>, parent_task_id: &str, requested_count: Option<usize>, hint: Option<&str>, use_mock: bool, override_cfg: Option<&OrchestratorModelOverride>, precreated_job_id: Option<String>,
) -> LokiroResult<DecomposeTaskOutcome> {
    let job_id = if let Some(existing_id) = precreated_job_id { existing_id } else {
        if state.store.has_active_runtime_job_for_task(parent_task_id, RuntimeJobKind::Decompose).await?
        { return Err(LokiroError::Conflict(format!("task '{parent_task_id}' is already being decomposed"))); }
        let job = state.store.create_runtime_job(RuntimeJob {
                id: String::new(), workspace_id: workspace_id.to_string(), run_id: run_id.map(ToString::to_string), task_id: parent_task_id.to_string(),
                job_kind: RuntimeJobKind::Decompose, status: RuntimeJobStatus::Running, provider: override_cfg.and_then(|o| o.provider), transport: None, agent_id: None,
                conversation_id: None, model: override_cfg.and_then(|o| o.model.clone()), effort: override_cfg.and_then(|o| o.effort), attempt_count: 1, last_error: None,
                payload_json: json!({ "requested_count": requested_count, "hint": hint, "use_mock": use_mock }), started_at: Utc::now(), updated_at: Utc::now(), finished_at: None,
            }).await?;
        job.id
    };

    let result = decompose_task_top_down_inner(state, workspace_id, run_id, parent_task_id, requested_count, hint, use_mock, override_cfg, &job_id).await;

    match &result {
        Ok(_) => { let _ = state.store.finish_runtime_job(&job_id, RuntimeJobStatus::Completed, None).await; }
        Err(err) => { let _ = state.store.finish_runtime_job(&job_id, RuntimeJobStatus::Failed, Some(&err.to_string())).await; }
    }

    result
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn decompose_task_top_down_inner(
    state: &AppState, workspace_id: &str, run_id: Option<&str>, parent_task_id: &str, requested_count: Option<usize>, hint: Option<&str>, use_mock: bool, override_cfg: Option<&OrchestratorModelOverride>, job_id: &str,
) -> LokiroResult<DecomposeTaskOutcome> {
    let workspace = state.store.get_workspace(workspace_id).await?;
    let mut parent = state.store.get_task(parent_task_id).await?;
    if parent.workspace_id != workspace_id { return Err(LokiroError::NotFound(format!("task '{parent_task_id}' in workspace '{workspace_id}'"))); }
    if parent.created_by_type != TaskAuthorType::Human {
        return Err(LokiroError::PolicyViolation(format!("agents may only decompose human-created tasks (max 1 layer under human nodes); '{parent_task_id}' was created by an agent")));
    }

    let existing_count = state.store.count_task_children(workspace_id, parent_task_id).await?;
    if existing_count >= MAX_CHILDREN_PER_PARENT {
        return Err(LokiroError::PolicyViolation(format!("task '{parent_task_id}' already has {existing_count} child nodes (max {MAX_CHILDREN_PER_PARENT} per layer)")));
    }

    let remaining = MAX_CHILDREN_PER_PARENT - existing_count;
    let target_count = requested_count.unwrap_or(remaining).clamp(1, remaining);

    let workspace_root = Path::new(&workspace.root_path);
    if parent.isolation_mode == IsolationMode::SharedLock && is_git_repo_with_head(workspace_root).await
        && let Ok(upgraded) = state.store.update_task(parent_task_id, TaskUpdatePatch { isolation_mode: Some(IsolationMode::GitWorktree), expected_version: Some(parent.version),..Default::default() }).await
    { parent = upgraded; }
    let binding =
        resolve_live_binding(state, workspace_id, workspace_root, &parent, override_cfg).await;

    let agent_id = format!("planner-{}-{}", binding.provider.as_str(), short_id(parent_task_id));

    if use_mock || binding.provider == AgentProvider::Mock {
        let mut created_tasks = Vec::new();
        let mut created_edges = Vec::new();
        let mut decompose_dispatch_payload = json!({ "provider": AgentProvider::Mock, "transport": binding.transport });
        if let Some(obj) = decompose_dispatch_payload.as_object_mut() { binding.telemetry.write_to_json_object(obj, None); }
        let _ = state.store.append_audit_event(workspace_id, run_id, Some(parent_task_id), Some(&agent_id), "task.decompose_dispatched", "system", decompose_dispatch_payload).await;

        let summary = format!("Created {target_count} bottom-level optimization case(s) under '{}'. Ready for Bottom-Up execution.", parent.title);
        let mock_base_title = compact_readable_title(&parent.title, 28);
        for idx in 1..=target_count {
            let ordinal = existing_count + idx;
            let mut child_meta = serde_json::Map::new();
            for key in INHERITED_DECOMPOSE_METADATA_KEYS {
                if let Some(val) = parent.metadata.get(key) { child_meta.insert((*key).to_string(), val.clone()); }
            }
            child_meta.insert("decomposed_by".to_string(), Value::String("top_down_planner".to_string()));
            child_meta.insert("case_index".to_string(), json!(ordinal));
            child_meta.insert("decomposition_summary".to_string(), json!(summary));
            child_meta.insert("shared_context_group".to_string(), json!(parent_task_id));
            let res = match state.store.create_subtask(CreateSubtaskInput {
                    workspace_id: workspace_id.to_string(), parent_task_id: parent_task_id.to_string(), title: format!("{mock_base_title} — Case {ordinal}"),
                    description: format!("Top-down decomposed optimization case #{ordinal} for '{}'.{}", parent.title, hint.map(|h| format!(" Focus: {h}")).unwrap_or_default()),
                    created_by_type: TaskAuthorType::Agent, created_by_id: agent_id.clone(), priority: Some(parent.priority),
                    isolation_mode: Some(if parent.isolation_mode == IsolationMode::ReadOnly {
                        IsolationMode::ReadOnly
                    } else { IsolationMode::GitWorktree }),
                    approval_policy: Some(ApprovalPolicy::OnComplete), write_scope: parent.write_scope.clone(), read_scope: parent.read_scope.clone(),
                    preferred_provider: parent.preferred_provider, edge_kind: Some(EdgeKind::HardDependency), metadata: Some(Value::Object(child_meta)),
                }).await
            {
                Ok(r) => r,
                Err(err) => {
                    let _ = state.store.append_audit_event(
                            workspace_id, run_id, Some(parent_task_id), Some(&agent_id), "task.decompose_failed", &format!("agent:{agent_id}"), json!({ "provider": AgentProvider::Mock, "transport": binding.transport, "error": err.to_string() }),
                        ).await;
                    return Err(err);
                }
            };
            created_tasks.push(res.task);
            created_edges.push(res.edge);
        }

        merge_task_metadata(state, parent_task_id, &[("decomposition_summary", json!(summary))]).await;
        let sibling_ids: Vec<String> = created_tasks.iter().map(|t| t.id.clone()).collect();
        for ct in &mut created_tasks {
            merge_task_metadata(state, &ct.id, &[("sibling_task_ids", json!(sibling_ids))]).await;
            if let Ok(refreshed) = state.store.get_task(&ct.id).await { *ct = refreshed; }
        }

        let final_count = state.store.count_task_children(workspace_id, parent_task_id).await?;
        let remaining_child_slots = MAX_CHILDREN_PER_PARENT.saturating_sub(final_count);
        let mut mock_complete_payload = json!({ "provider": AgentProvider::Mock, "transport": binding.transport, "created_count": created_tasks.len(), "remaining_child_slots": remaining_child_slots, "summary": summary });
        if let Some(obj) = mock_complete_payload.as_object_mut() { binding.telemetry.write_to_json_object(obj, None); }
        let _ = state.store.append_audit_event(workspace_id, run_id, Some(parent_task_id), Some(&agent_id), "task.decompose_completed", &format!("agent:{agent_id}"), mock_complete_payload).await;

        let mock_model = binding.model.clone().unwrap_or_else(|| "mock-planner".to_string());
        let est_in = (estimate_tokens(&parent.description) as u64).max(600);
        let cache_read = est_in * 70 / 100;
        let _ = state.store.record_llm_usage(LlmUsageRecord {
                id: String::new(), workspace_id: workspace_id.to_string(), run_id: run_id.map(ToString::to_string), task_id: Some(parent_task_id.to_string()),
                step_id: Some(format!("decompose-{}", short_id(parent_task_id))), agent_id: Some(agent_id.clone()), provider: AgentProvider::Mock,
                transport: AgentTransport::InProcess, model: mock_model.clone(), phase: "decomposing".to_string(), input_tokens: est_in.saturating_sub(cache_read),
                cache_read_tokens: cache_read, cache_write_tokens: 0, output_tokens: 280, thinking_tokens: 80, context_window: Some(default_context_window(&mock_model)),
                context_used_tokens: Some(est_in.saturating_add(280)), ttft_ms: Some(150), streaming_ms: Some(250), duration_ms: 420, tool_calls_count: created_tasks.len() as u64, tool_exec_ms: 25, cost_usd: None, cache_savings_usd: None, estimated: true,
                metadata: json!({ "created_count": created_tasks.len() }), created_at: Utc::now(),
            }).await;

        return Ok(DecomposeTaskOutcome { parent_task_id: parent_task_id.to_string(), created_tasks, created_edges, remaining_child_slots, summary });
    }

    let Some(adapter) = binding.adapter else {
        return Err(LokiroError::Runtime(binding.fallback_reason.unwrap_or_else(|| "No live runtime adapter available for AI decomposition; pass use_mock=true or connect an agent runtime.".to_string())));
    };

    let all_tasks_before = state.store.list_tasks(workspace_id, None).await?;
    let all_edges_before = state.store.list_edges(workspace_id).await?;
    let docs = state.store.list_context_docs(workspace_id).await?;

    let existing_children_ids: HashSet<String> = all_tasks_before.iter().filter(|t| t.parent_task_id.as_deref() == Some(parent_task_id)).map(|t| t.id.clone()).collect();

    let ws_info = state.store.get_workspace(workspace_id).await.ok();
    let resolved_ws_root_str =
        crate::workspace_path::resolve_local_workspace_root_path(&workspace_root.to_string_lossy());
    let ws_name_display = ws_info.as_ref().map(|w| w.name.clone()).unwrap_or_else(|| { crate::workspace_path::default_workspace_name_from_path(&resolved_ws_root_str) });
    let prefix_bundle = build_static_context_prefix(workspace_id, Some(ws_name_display.as_str()), state.http_port, Some(workspace_root), &docs, &parent, &all_tasks_before, &all_edges_before, None);
    let system_prefix = prefix_bundle.system_prefix;

    let parent_packet = build_context_packet(&parent, run_id, &docs, Vec::new(), Vec::new(), Vec::new(), None);
    let mut decompose_seen_doc_versions = prefix_bundle.pinned_doc_versions.clone();
    let scoped_docs_section = if parent_packet.scoped_docs.is_empty() { String::new() } else {
        let rendered: Vec<String> = parent_packet.scoped_docs.iter().map(|d| {
                decompose_seen_doc_versions.insert(d.id.clone(), d.version);
                format!("### {} ({})\n{}", d.title, d.slug, d.content)
            }).collect();
        format!("\n\n## Scoped Context Docs\n{}", rendered.join("\n\n"))
    };

    let antigravity_mcp_note = if binding.transport == AgentTransport::AntigravityConversation {
        format!(
            "\n7. IMPORTANT (Antigravity Conversation Mode): `ConversationService` only returns a short summary, so you MUST register every child task via MCP tool `task_create_subtask(workspace_id=\"{workspace_id}\", parent_task_id=\"{parent_task_id}\", agent_id=\"{agent_id}\", ...)` using the `lokiro` MCP endpoint `http://127.0.0.1:{}/mcp`.",
            state.http_port
        )
    } else { String::new() };

    let delta_prompt = format!(
        "You are performing Top-Down planning & decomposition in Lokiro for human-created task `{parent_task_id}` (Workspace `{workspace_id}`).\n\
         Parent Title: {title}\n\
         Parent Description: {desc}\n\
         Existing children: {existing_count} / {MAX_CHILDREN_PER_PARENT} (you may create at most {target_count} more).\n\
         {hint_line}{scoped_docs_section}\
         \nRules:\n\
         1. Do NOT implement code edits yet — only decompose into concrete bottom-level optimization cases that can later run Bottom-Up.\n\
         2. Maximum {MAX_CHILDREN_PER_PARENT} total children per layer; create at most {target_count} child case(s), strictly one layer under `{parent_task_id}`.\n\
         3. All implementation subtasks MUST use `isolation_mode=\"git_worktree\"` (each subtask runs inside its own isolated Git worktree; any merge conflicts on integration will be resolved jointly by both conflicting agents). Assign disjoint `write_scope` globs across siblings when possible so they execute concurrently in parallel worktrees without merge overlap while sharing a byte-stable cacheable context prefix.\n\
         4. Use the Workspace Architecture & Hot-File Map above to name the exact target file paths, key functions/structs, and `write_scope`/`read_scope` globs inside each subtask's description so downstream workers jump straight to target code instead of re-scanning the repository.\n\
         5. Keep every subtask `title` short and scannable (Chinese <= 18 chars or English <= 48 chars): use a crisp verb-object phrase describing the core action. Do NOT copy the parent title, do NOT append crate/module parenthetical suffixes or long comma-separated lists — put all paths, symbols, and acceptance criteria inside `description`.\n\
         6. Either call MCP tool `task_create_subtask(workspace_id=\"{workspace_id}\", parent_task_id=\"{parent_task_id}\", agent_id=\"{agent_id}\", ...)` for each case, OR return JSON strictly matching: {{\"subtasks\": [{{\"title\": \"...\", \"description\": \"...\", \"write_scope\": [\"...\"]}}]}}.{antigravity_mcp_note}",
        title = parent.title, desc = parent.description, hint_line = hint.map(|h| format!("Director Hint: {h}\n")).unwrap_or_default(), scoped_docs_section = scoped_docs_section, antigravity_mcp_note = antigravity_mcp_note,
    );

    let exec_mode = match run_id {
        Some(rid) => resolve_run_execution_mode(state, workspace_id, rid).await,
        None => resolve_workspace_execution_mode(state, workspace_id).await,
    };
    let is_sequential = exec_mode.is_sequential_single_window();

    let prior_single_window = if is_sequential {
        if let Some(rid) = run_id {
            load_single_window_session(&state.store, workspace_id, rid)
                .await
                .filter(|s| s.provider == binding.provider && s.transport == binding.transport)
        } else {
            None
        }
    } else {
        None
    };

    let (effective_system_prefix, effective_prefix_sha256) = match prior_single_window
        .as_ref()
        .and_then(|s| s.frozen_system_prompt.as_ref().map(|p| (p.clone(), s.prefix_sha256.clone())))
    {
        Some((frozen, sha)) => {
            let hash = sha.unwrap_or_else(|| short_sha256(&frozen));
            (frozen, hash)
        }
        None => (system_prefix.clone(), prefix_bundle.prefix_sha256.clone()),
    };
    let decompose_session_continuation = prior_single_window
        .as_ref()
        .map(|s| SessionContinuation::Resume { session_id: s.conversation_id.clone() });
    let decompose_history = match binding.transport {
        AgentTransport::CodexApi | AgentTransport::GeminiApi | AgentTransport::AntigravityConversation => {
            prior_single_window.as_ref().map(|s| s.turns.clone()).unwrap_or_default()
        }
        _ => Vec::new(),
    };

    let full_prompt = format!("{effective_system_prefix}\n\n{delta_prompt}");
    let (effective_prompt, effective_sys_prompt) = match binding.transport {
        AgentTransport::CodexApi
        | AgentTransport::GeminiApi
        | AgentTransport::AntigravityConversation => { (delta_prompt.clone(), Some(effective_system_prefix.clone())) }
        AgentTransport::CodexExec | AgentTransport::CodexAppServer => {
            if decompose_session_continuation.is_some() {
                (delta_prompt.clone(), Some(effective_system_prefix.clone()))
            } else {
                (full_prompt.clone(), Some(effective_system_prefix.clone()))
            }
        }
        _ => (full_prompt.clone(), Some(effective_system_prefix.clone())),
    };

    let mut live_dispatch_payload = json!({ "provider": binding.provider, "transport": binding.transport, "execution_mode": exec_mode });
    if let Some(obj) = live_dispatch_payload.as_object_mut() { binding.telemetry.write_to_json_object(obj, None); }
    let _ = state.store.append_audit_event(workspace_id, run_id, Some(parent_task_id), Some(&agent_id), "task.decompose_dispatched", "system", live_dispatch_payload).await;

    let (events_tx, events_rx) = mpsc::channel(32);
    let runtime_telemetry = Arc::new(tokio::sync::Mutex::new(RuntimeTelemetryState::new(binding.telemetry.clone())));
    let events_handle = spawn_adapter_event_relay(
        state.store.clone(), workspace_id.to_string(), run_id.map(ToString::to_string), parent_task_id.to_string(), agent_id.clone(), "decomposing",
        TelemetryRelayContext { transport: binding.transport, shared: runtime_telemetry.clone(), sync_agent_metadata: false, job_ids: vec![job_id.to_string()] }, false, events_rx,
    );
    let prompt_for_usage = full_prompt.clone();
    let step_id_for_usage = format!("decompose-{}", short_id(parent_task_id));
    let mut decompose_meta = parent.metadata.clone();
    let resolved_ws_root =
        enrich_workspace_exec_metadata(state, &mut decompose_meta, workspace_id, workspace_root).await;
    if let Some(obj) = decompose_meta.as_object_mut() {
        obj.insert("fallback_full_prompt".to_string(), json!(full_prompt));
        if is_sequential && binding.transport == AgentTransport::AntigravityConversation {
            obj.insert("capture_waiting_for_user".to_string(), json!(true));
        }
    }
    let ctx = ExecutionContext {
        workspace_id: workspace_id.to_string(), run_id: run_id.map(ToString::to_string), step_id: step_id_for_usage.clone(), agent_id: agent_id.clone(), task: parent.clone(),
        workspace_root: resolved_ws_root.clone(), working_dir: resolved_ws_root, mcp_server_url: Some(format!("http://127.0.0.1:{}/mcp", state.http_port)), prompt: effective_prompt.clone(), system_prompt: effective_sys_prompt, session_continuation: decompose_session_continuation,
        cache_key: Some(lokiro_core::derive_prompt_cache_key(workspace_id, &effective_prefix_sha256)), conversation_history: decompose_history,
        model: binding.telemetry.adapter_model.clone(), effort: binding.effort, approval_handler: None, metadata: decompose_meta,
    };

    let outcome = match adapter.execute(ctx, events_tx).await {
        Ok(outcome) => { let _ = events_handle.await; outcome }
        Err(err) => {
            let _ = events_handle.await;
            let (err_telemetry, conv_id) = { let guard = runtime_telemetry.lock().await; (guard.telemetry.clone(), guard.conversation_id.clone()) };
            let mut fail_payload = json!({ "provider": binding.provider, "transport": binding.transport, "conversation_id": conv_id, "error": err.to_string() });
            if let Some(obj) = fail_payload.as_object_mut() { err_telemetry.write_to_json_object(obj, conv_id.as_deref()); }
            let _ = state.store.append_audit_event(workspace_id, run_id, Some(parent_task_id), Some(&agent_id), "task.decompose_failed", &format!("agent:{agent_id}"), fail_payload).await;
            return Err(err);
        }
    };

    let (final_telemetry, conv_id) = {
        let mut guard = runtime_telemetry.lock().await;
        guard.merge_outcome(&outcome);
        (guard.telemetry.clone(), guard.conversation_id.clone())
    };
    let effective_model = final_telemetry.effective_model.clone();

    record_antigravity_project_outcome(state, workspace_id, run_id, Some(parent_task_id), Some(&agent_id), "decomposing", &outcome).await;

    record_step_usage(state, workspace_id, run_id, Some(parent_task_id), Some(&step_id_for_usage), Some(&agent_id), binding.provider, binding.transport, effective_model.as_deref(), "decomposing", &prompt_for_usage, &outcome).await;

    let generated_title = extract_generated_title_from_outcome(&outcome);

    finalize_decompose_outcome(FinalizeDecomposeParams {
        state, workspace_id, run_id, parent: &parent, agent_id: &agent_id, provider: binding.provider, transport: binding.transport, telemetry: &final_telemetry,
        conversation_id: conv_id, generated_title, summary: outcome.summary, prompt_text: Some(effective_prompt), system_prefix: Some(effective_system_prefix),
        prefix_sha256: Some(effective_prefix_sha256), seen_doc_versions: decompose_seen_doc_versions, existing_children_ids, target_count, recovered: false,
    }).await
}

pub(super) struct FinalizeDecomposeParams<'a> {
    pub(super) state: &'a AppState,
    pub(super) workspace_id: &'a str,
    pub(super) run_id: Option<&'a str>,
    pub(super) parent: &'a TaskNode,
    pub(super) agent_id: &'a str,
    pub(super) provider: AgentProvider,
    pub(super) transport: AgentTransport,
    pub(super) telemetry: &'a ModelTelemetrySpec,
    pub(super) conversation_id: Option<String>,
    pub(super) generated_title: Option<String>,
    pub(super) summary: String,
    pub(super) prompt_text: Option<String>,
    pub(super) system_prefix: Option<String>,
    pub(super) prefix_sha256: Option<String>,
    pub(super) seen_doc_versions: BTreeMap<String, i64>,
    pub(super) existing_children_ids: HashSet<String>,
    pub(super) target_count: usize,
    pub(super) recovered: bool,
}

pub(super) async fn finalize_decompose_outcome(params: FinalizeDecomposeParams<'_>) -> LokiroResult<DecomposeTaskOutcome> {
    let FinalizeDecomposeParams {
        state, workspace_id, run_id, parent, agent_id, provider, transport, telemetry, conversation_id, generated_title, summary, prompt_text, system_prefix, prefix_sha256, seen_doc_versions, existing_children_ids, target_count, recovered,
    } = params;

    let parent_task_id = parent.id.as_str();
    let effective_model = telemetry.effective_model.clone();
    let mut created_tasks = Vec::new();
    let mut created_edges = Vec::new();

    // Check if the live agent already created child tasks via MCP `task_create_subtask`.
    let all_tasks_after = state.store.list_tasks(workspace_id, None).await?;
    let all_edges_after = state.store.list_edges(workspace_id).await?;
    for t in all_tasks_after {
        if t.parent_task_id.as_deref() == Some(parent_task_id)
            && t.status != TaskStatus::Cancelled
            && !existing_children_ids.contains(&t.id)
        {
            if let Some(edge) = all_edges_after.iter().find(|e| e.from_task_id == parent_task_id && e.to_task_id == t.id)
            { created_edges.push(edge.clone()); }
            created_tasks.push(t);
        }
    }

    // If the live agent returned JSON subtasks instead of calling MCP directly, persist them safely.
    if created_tasks.is_empty() && !summary.trim().is_empty() && target_count > 0 {
        let parsed = parse_planned_subtasks(&summary);
        for spec in parsed.into_iter().take(target_count) {
            if spec.title.trim().is_empty() { continue; }
            let mut child_meta = serde_json::Map::new();
            for key in INHERITED_DECOMPOSE_METADATA_KEYS {
                if let Some(val) = parent.metadata.get(key) { child_meta.insert((*key).to_string(), val.clone()); }
            }
            child_meta.insert("decomposed_by".to_string(), Value::String("top_down_planner".to_string()));

            let res = match state.store.create_subtask(CreateSubtaskInput {
                    workspace_id: workspace_id.to_string(), parent_task_id: parent_task_id.to_string(), title: spec.title, description: spec.description,
                    created_by_type: TaskAuthorType::Agent, created_by_id: agent_id.to_string(), priority: spec.priority.or(Some(parent.priority)),
                    isolation_mode: Some(match spec.isolation_mode { Some(IsolationMode::ReadOnly) => IsolationMode::ReadOnly, _ => IsolationMode::GitWorktree }),
                    approval_policy: Some(ApprovalPolicy::OnComplete), write_scope: if spec.write_scope.is_empty() { parent.write_scope.clone() } else { spec.write_scope },
                    read_scope: spec.read_scope, preferred_provider: parent.preferred_provider, edge_kind: Some(EdgeKind::HardDependency), metadata: Some(Value::Object(child_meta)),
                }).await
            {
                Ok(r) => r,
                Err(err) => {
                    let mut fail_payload = json!({ "provider": provider, "transport": transport, "conversation_id": conversation_id, "error": err.to_string() });
                    if let Some(obj) = fail_payload.as_object_mut() { telemetry.write_to_json_object(obj, conversation_id.as_deref()); }
                    let _ = state.store.append_audit_event(workspace_id, run_id, Some(parent_task_id), Some(agent_id), "task.decompose_failed", &format!("agent:{agent_id}"), fail_payload).await;
                    return Err(err);
                }
            };
            created_tasks.push(res.task);
            created_edges.push(res.edge);
        }
    }

    // Non-destructively normalize overly long newly created agent subtask titles while keeping
    // concise titles untouched and preserving the full original title in metadata + description.
    for ct in &mut created_tasks {
        let manually_edited = ct.metadata.get("title_manually_edited").and_then(Value::as_bool).unwrap_or(false);
        if ct.created_by_type == TaskAuthorType::Agent
            && !manually_edited
            && is_overly_long_task_title(&ct.title)
        {
            let compacted = compact_readable_title(&ct.title, 40);
            if !compacted.is_empty() && compacted != ct.title {
                let original_title = ct.title.clone();
                let next_desc = if ct.description.trim().is_empty() { original_title.clone() } else if ct.description.contains(&original_title) { ct.description.clone() } else { format!("{original_title}\n\n{}", ct.description.trim()) };
                let mut meta_map = match ct.metadata.clone() { Value::Object(m) => m, _ => serde_json::Map::new() };
                meta_map.entry("original_title".to_string()).or_insert_with(|| json!(original_title));
                meta_map.insert("title_auto_compacted".to_string(), json!(true));
                if let Ok(updated) = state.store.update_task(&ct.id, TaskUpdatePatch { title: Some(compacted), description: Some(next_desc), metadata: Some(Value::Object(meta_map)), expected_version: None, ..Default::default() }).await
                { *ct = updated; }
            }
        }
    }

    let exec_mode = match run_id {
        Some(rid) => resolve_run_execution_mode(state, workspace_id, rid).await,
        None => resolve_workspace_execution_mode(state, workspace_id).await,
    };
    let is_sequential = exec_mode.is_sequential_single_window();

    // Persist sanitized decomposition understanding & conversation ID onto parent and all newly created subtasks.
    let clean_summary = sanitize_decomposition_summary(&summary, &parent.title, &created_tasks);
    let mut parent_patch = Vec::new();
    if !clean_summary.is_empty() { parent_patch.push(("decomposition_summary", json!(clean_summary))); }
    if let Some(ref cid) = conversation_id {
        parent_patch.push(("decomposition_conversation_id", json!(cid)));
        parent_patch.push(("shared_conversation_id", json!(cid)));
        parent_patch.push(("shared_conversation_provider", json!(provider.as_str())));
        parent_patch.push(("shared_conversation_transport", json!(transport.as_str())));
        if is_sequential {
            parent_patch.push(("single_window_conversation_id", json!(cid)));
        }
    }
    if !parent_patch.is_empty() { merge_task_metadata(state, parent_task_id, &parent_patch).await; }
    if let Some(ref candidate) = generated_title {
        maybe_sync_generated_task_title(&state.store, parent_task_id, candidate, "decompose_outcome").await;
    }

    let sibling_ids: Vec<String> = created_tasks.iter().map(|t| t.id.clone()).collect();
    for ct in &mut created_tasks {
        let mut child_patch = vec![("inherited_parent_title", json!(parent.title)), ("inherited_parent_description", json!(parent.description)), ("shared_context_group", json!(parent_task_id)), ("sibling_task_ids", json!(sibling_ids))];
        if !clean_summary.is_empty() { child_patch.push(("decomposition_summary", json!(clean_summary))); }
        for key in INHERITED_DECOMPOSE_METADATA_KEYS {
            if !ct.metadata.get(key).is_some_and(|v| !v.is_null())
                && let Some(val) = parent.metadata.get(key)
            { child_patch.push((key, val.clone())); }
        }
        if let Some(ref cid) = conversation_id {
            child_patch.push(("parent_conversation_id", json!(cid)));
            child_patch.push(("shared_conversation_id", json!(cid)));
            child_patch.push(("shared_conversation_provider", json!(provider.as_str())));
            child_patch.push(("shared_conversation_transport", json!(transport.as_str())));
            if is_sequential {
                child_patch.push(("single_window_conversation_id", json!(cid)));
            }
        }
        merge_task_metadata(state, &ct.id, &child_patch).await;
        if let Ok(refreshed) = state.store.get_task(&ct.id).await { *ct = refreshed; }
    }

    if let Some(ref cid) = conversation_id {
        let prior_window = if is_sequential && let Some(rid) = run_id {
            load_single_window_session(&state.store, workspace_id, rid).await
        } else {
            None
        };
        let mut turns = prior_window.as_ref().map(|s| s.turns.clone()).unwrap_or_default();
        if let Some(pt) = prompt_text {
            append_session_turn_bounded(&mut turns, pt, if clean_summary.is_empty() { summary.clone() } else { clean_summary.clone() });
        }
        let mut merged_doc_versions = prior_window.as_ref().map(|s| s.seen_doc_versions.clone()).unwrap_or_default();
        for (k, v) in seen_doc_versions { merged_doc_versions.insert(k, v); }
        let mut seen_task_ids = prior_window.as_ref().map(|s| s.seen_task_ids.clone()).unwrap_or_default();
        if !seen_task_ids.iter().any(|id| id == parent_task_id) { seen_task_ids.push(parent_task_id.to_string()); }
        let mut window_task_sequence = prior_window.as_ref().map(|s| s.window_task_sequence.clone()).unwrap_or_default();
        let seq_tag = format!("decompose:{parent_task_id}");
        if !window_task_sequence.iter().any(|s| s == &seq_tag) { window_task_sequence.push(seq_tag); }

        let session = SharedConversationSession {
            conversation_id: cid.clone(), provider, transport, model: effective_model.clone(), turns,
            frozen_system_prompt: prior_window.as_ref().and_then(|s| s.frozen_system_prompt.clone()).or(system_prefix),
            prefix_sha256: prior_window.as_ref().and_then(|s| s.prefix_sha256.clone()).or(prefix_sha256),
            seen_doc_versions: merged_doc_versions,
            seen_message_ids: prior_window.as_ref().map(|s| s.seen_message_ids.clone()).unwrap_or_default(),
            seen_handoff_fingerprints: prior_window.as_ref().map(|s| s.seen_handoff_fingerprints.clone()).unwrap_or_default(),
            seen_supplement_count: prior_window.as_ref().map(|s| s.seen_supplement_count).unwrap_or(0),
            seen_task_ids,
            pending_incremental_notes: prior_window.as_ref().map(|s| s.pending_incremental_notes.clone()).unwrap_or_default(),
            delivered_incremental_note_ids: prior_window.as_ref().map(|s| s.delivered_incremental_note_ids.clone()).unwrap_or_default(),
            window_task_sequence,
            clarification_rounds_by_task: prior_window.as_ref().map(|s| s.clarification_rounds_by_task.clone()).unwrap_or_default(),
        };
        save_workspace_shared_session(&state.store, workspace_id, run_id, parent_task_id, &session).await;
        if is_sequential {
            if let Some(rid) = run_id {
                save_single_window_session(&state.store, workspace_id, rid, &session).await;
            } else {
                let ws_scope = workspace_shared_scope(workspace_id, None);
                save_shared_session(&state.store, &ws_scope, &single_window_workspace_session_key(workspace_id), &session).await;
            }
        }
    }

    let final_count = state.store.count_task_children(workspace_id, parent_task_id).await?;
    let remaining_child_slots = MAX_CHILDREN_PER_PARENT.saturating_sub(final_count);

    let outcome_summary = if clean_summary.is_empty() { summary } else { clean_summary };

    let mut completed_payload = json!({
        "provider": provider, "transport": transport, "conversation_id": conversation_id, "created_count": created_tasks.len(), "remaining_child_slots": remaining_child_slots, "summary": outcome_summary, "recovered": recovered,
    });
    if let Some(obj) = completed_payload.as_object_mut() { telemetry.write_to_json_object(obj, conversation_id.as_deref()); }
    let _ = state.store.append_audit_event(workspace_id, run_id, Some(parent_task_id), Some(agent_id), "task.decompose_completed", &format!("agent:{agent_id}"), completed_payload).await;

    Ok(DecomposeTaskOutcome { parent_task_id: parent_task_id.to_string(), created_tasks, created_edges, remaining_child_slots, summary: outcome_summary })
}
