use super::*;

const INHERITED_DECOMPOSE_METADATA_KEYS: &[&str] = &[
    "priority_level", "model", "effort", "connector_profile_id", "runtime_hint", "shared_conversation",
    "shared_conversation_mode", "subagent_assist", "subagent_max_parallel", "subagent_allow_write", "subagent_model",
    "subagent_policy",
];

#[derive(Debug, Clone, serde::Serialize)]
pub struct DecomposeTaskOutcome { pub parent_task_id: String, pub created_tasks: Vec<TaskNode>, pub created_edges: Vec<TaskEdge>, pub remaining_child_slots: usize, pub summary: String }

#[derive(Debug, Clone, serde::Serialize)]
pub struct BatchDecomposeItemOutcome {
    pub task_id: String, pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub outcome: Option<DecomposeTaskOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub error: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct BatchDecomposeOutcome { pub workspace_id: String, pub total_requested: usize, pub succeeded: usize, pub failed: usize, pub results: Vec<BatchDecomposeItemOutcome> }

#[derive(Debug, serde::Deserialize)]
struct PlannedSubtaskSpec {
    title: String, #[serde(default)] description: String, #[serde(default)] write_scope: Vec<String>,
    #[serde(default)] read_scope: Vec<String>, #[serde(default)] isolation_mode: Option<IsolationMode>, #[serde(default)] priority: Option<i32>,
}
#[derive(Debug, serde::Deserialize)]
struct PlannedSubtasksEnvelope { subtasks: Vec<PlannedSubtaskSpec> }

#[derive(Clone, Copy)]
struct DecomposeAuditCtx<'a> {
    workspace_id: &'a str, run_id: Option<&'a str>, parent_task_id: &'a str, agent_id: &'a str,
    provider: AgentProvider, transport: AgentTransport, telemetry: &'a ModelTelemetrySpec,
}

impl DecomposeAuditCtx<'_> {
    async fn emit(&self, state: &AppState, event_type: &str, actor: &str, conv_id: Option<&str>, mut extra: Value) {
        if let Some(obj) = extra.as_object_mut() { obj.insert("provider".into(), json!(self.provider)); obj.insert("transport".into(), json!(self.transport)); }
        let payload = with_telemetry_fields(extra, self.telemetry, conv_id);
        let _ = state.store.append_audit_event(self.workspace_id, self.run_id, Some(self.parent_task_id), Some(self.agent_id), event_type, actor, payload).await;
    }
    #[allow(clippy::too_many_arguments)]
    async fn create_subtask(&self, state: &AppState, conv_id: Option<&str>, parent: &TaskNode, title: String, description: String, priority: i32, isolation: IsolationMode, write_scope: Vec<String>, read_scope: Vec<String>, meta: serde_json::Map<String, Value>) -> LokiroResult<(TaskNode, TaskEdge)> {
        let input = CreateSubtaskInput {
            workspace_id: self.workspace_id.into(), parent_task_id: self.parent_task_id.into(), title, description, created_by_type: TaskAuthorType::Agent,
            created_by_id: self.agent_id.into(), priority: Some(priority), isolation_mode: Some(isolation), approval_policy: Some(ApprovalPolicy::OnComplete),
            write_scope, read_scope, preferred_provider: parent.preferred_provider, edge_kind: Some(EdgeKind::HardDependency), metadata: Some(Value::Object(meta)),
        };
        match state.store.create_subtask(input).await {
            Ok(r) => Ok((r.task, r.edge)),
            Err(err) => { self.emit(state, "task.decompose_failed", &format!("agent:{}", self.agent_id), conv_id, json!({ "error": err.to_string() })).await; Err(err) }
        }
    }
}

fn parse_planned_subtasks(raw: &str) -> Vec<PlannedSubtaskSpec> {
    let t = raw.trim();
    if let Ok(env) = serde_json::from_str::<PlannedSubtasksEnvelope>(t) { return env.subtasks; }
    if let Ok(arr) = serde_json::from_str::<Vec<PlannedSubtaskSpec>>(t) { return arr; }
    if let Some(s) = t.find('{') && let Some(e) = t.rfind('}') && e > s && let Ok(env) = serde_json::from_str::<PlannedSubtasksEnvelope>(&t[s..=e]) { return env.subtasks; }
    if let Some(s) = t.find('[') && let Some(e) = t.rfind(']') && e > s && let Ok(arr) = serde_json::from_str::<Vec<PlannedSubtaskSpec>>(&t[s..=e]) { return arr; }
    Vec::new()
}

fn inherit_parent_metadata(parent_meta: &Value) -> serde_json::Map<String, Value> {
    let mut map = serde_json::Map::new();
    for &key in INHERITED_DECOMPOSE_METADATA_KEYS { if let Some(val) = parent_meta.get(key) { map.insert(key.into(), val.clone()); } }
    map.insert("decomposed_by".into(), Value::String("top_down_planner".into()));
    map
}

fn make_decompose_job(workspace_id: &str, run_id: Option<&str>, task_id: &str, status: RuntimeJobStatus, override_cfg: Option<&OrchestratorModelOverride>, payload: Value) -> RuntimeJob {
    let mut job = new_runtime_job(workspace_id, run_id, task_id, RuntimeJobKind::Decompose, status, payload);
    (job.provider, job.model, job.effort) = (override_cfg.and_then(|o| o.provider), override_cfg.and_then(|o| o.model.clone()), override_cfg.and_then(|o| o.effort));
    job
}

fn push_shared_conv_meta(patch: &mut Vec<(&'static str, Value)>, cid: &str, provider: AgentProvider, transport: AgentTransport, primary_key: &'static str) {
    patch.extend([(primary_key, json!(cid)), ("shared_conversation_id", json!(cid)), ("shared_conversation_provider", json!(provider.as_str())), ("shared_conversation_transport", json!(transport.as_str()))]);
}

/// Performs Stage 1 Top-Down understanding & decomposition in parallel across all Human-created
/// nodes reachable from `entry_task_ids`, replanning incrementally and pipelining ready subtasks.
pub async fn run_top_down_decompose_phase(state: &AppState, run_id: &str, use_mock: bool) -> LokiroResult<usize> {
    let run = state.store.get_run(run_id).await?;
    let (ws_id, mode) = (run.workspace_id.clone(), if use_mock { RunDispatchMode::Mock } else { RunDispatchMode::Live });
    let run_override = run_model_override(&state.store, run_id).await;
    let _ = ensure_run_runtime_state(&state.store, run_id, &ws_id, mode).await;
    let _ = state.store.set_run_decomposing(run_id, true).await;
    let res = run_top_down_decompose_phase_inner(state, &run, &ws_id, use_mock, run_override).await;
    let _ = state.store.set_run_decomposing(run_id, false).await;
    if let Err(ref err) = res {
        let _ = state.store.append_audit_event(&ws_id, Some(run_id), None, None, "run.decomposing_completed", "system", json!({ "created_subtasks": 0, "error": err.to_string() })).await;
    }
    res
}

async fn run_top_down_decompose_phase_inner(
    state: &AppState, run: &lokiro_core::WorkflowRun, ws_id: &str, use_mock: bool, run_override: Option<OrchestratorModelOverride>,
) -> LokiroResult<usize> {
    let (run_id, mode) = (run.id.as_str(), if use_mock { RunDispatchMode::Mock } else { RunDispatchMode::Live });
    let exec_mode = resolve_run_execution_mode(state, ws_id, run_id).await;
    let is_sequential = exec_mode.is_sequential_single_window();
    let _ = state.store.append_audit_event(ws_id, Some(run_id), None, None, "run.decomposing_started", "system", json!({ "entry_task_ids": run.compiled_plan.entry_task_ids, "mode": if use_mock { "mock" } else { "live" }, "parallel": !is_sequential, "execution_mode": exec_mode })).await;
    let (all_tasks, all_edges) = (state.store.list_tasks(ws_id, None).await?, state.store.list_edges(ws_id).await?);
    let task_by_id: HashMap<&str, &TaskNode> = all_tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    let (mut queue, mut visited, mut parent_hints, mut targets) = (run.compiled_plan.entry_task_ids.iter().cloned().collect::<VecDeque<_>>(), HashSet::new(), HashMap::<String, String>::new(), Vec::new());

    while let Some(node_id) = queue.pop_front() {
        if !visited.insert(node_id.clone()) { continue; }
        let Some(&node) = task_by_id.get(node_id.as_str()) else { continue; };
        if node.status == TaskStatus::Cancelled || node.created_by_type != TaskAuthorType::Human { continue; }
        let mut child_ids: Vec<String> = all_tasks.iter().filter(|t| t.parent_task_id.as_deref() == Some(node.id.as_str()) && t.status != TaskStatus::Cancelled).map(|t| t.id.clone()).collect();
        for edge in &all_edges {
            if edge.from_task_id == node.id && task_by_id.get(edge.to_task_id.as_str()).is_some_and(|t| t.status != TaskStatus::Cancelled) && !child_ids.contains(&edge.to_task_id) { child_ids.push(edge.to_task_id.clone()); }
        }
        let has_agent_child = child_ids.iter().any(|cid| task_by_id.get(cid.as_str()).is_some_and(|c| c.created_by_type == TaskAuthorType::Agent));
        let parent_ctx = parent_hints.get(&node.id).cloned();
        for cid in &child_ids {
            if let Some(&child) = task_by_id.get(cid.as_str()) && child.created_by_type == TaskAuthorType::Human {
                let hint = match &parent_ctx { Some(p) => format!("{p} -> Human task '{}' ({})", node.title, node.description), None => format!("Top goal '{}' ({})", node.title, node.description) };
                parent_hints.entry(child.id.clone()).or_insert(hint);
                queue.push_back(child.id.clone());
            }
        }
        if child_ids.len() >= MAX_CHILDREN_PER_PARENT || has_agent_child || node.status == TaskStatus::Done { continue; }
        if child_ids.is_empty() { targets.push((node.id.clone(), use_mock.then_some(2), parent_ctx)); }
        else if !use_mock {
            let existing: Vec<String> = child_ids.iter().filter_map(|cid| task_by_id.get(cid.as_str()).map(|t| format!("- {}", t.title))).collect();
            let supplement = format!("{}Existing human child tasks:\n{}\nOnly add new child cases (<= {} total) if a critical sub-problem is missing; otherwise return {{\"subtasks\": []}} and summarize how the parent goal breaks down.", parent_ctx.as_ref().map(|p| format!("Parent understanding: {p}\n")).unwrap_or_default(), existing.join("\n"), MAX_CHILDREN_PER_PARENT);
            targets.push((node.id.clone(), None, Some(supplement)));
        }
    }

    if targets.is_empty() {
        let _ = state.store.append_audit_event(ws_id, Some(run_id), None, None, "run.decomposing_completed", "system", json!({ "created_subtasks": 0 })).await;
        return Ok(0);
    }
    let mut still_decomposing: HashSet<String> = targets.iter().map(|(tid, _, _)| tid.clone()).collect();
    let mut queued = Vec::with_capacity(targets.len());
    for (task_id, requested, hint) in targets {
        let payload = json!({ "requested_count": requested, "hint": hint, "use_mock": use_mock });
        let job = state.store.create_runtime_job(make_decompose_job(ws_id, Some(run_id), &task_id, RuntimeJobStatus::Pending, run_override.as_ref(), payload)).await?;
        queued.push((task_id, requested, hint, job.id));
    }
    // Immediately block decomposing nodes (and their ancestors).
    // In parallel mode, also pipeline-dispatch any already-ready leaves at t=0;
    // in sequential_single_window mode, strictly defer leaf dispatch until all decomposition completes
    // so decomposition and execution share one conversation window without concurrent windows.
    let _ = state.store.replan_run_preserving_progress(run_id, run.compiled_plan.clone(), &still_decomposing).await;
    if !is_sequential {
        dispatch_run_for_mode(state, run_id, mode, "decompose_initial").await;
    }

    let mut total_created = 0usize;
    if is_sequential {
        let sem = Arc::new(Semaphore::new(1));
        for (task_id, requested, hint, job_id) in queued {
            let _permit = sem.acquire().await;
            if let Ok(latest) = state.store.get_run(run_id).await && !is_active_run_status(latest.status) {
                let _ = state.store.finish_runtime_job(&job_id, RuntimeJobStatus::Cancelled, Some("run terminated during sequential decompose")).await;
                break;
            }
            let dec_res = decompose_task_top_down_in_run(state, ws_id, Some(run_id), &task_id, requested, hint.as_deref(), use_mock, run_override.as_ref(), Some(job_id)).await;
            still_decomposing.remove(&task_id);
            match dec_res {
                Ok(o) => total_created += o.created_tasks.len(),
                Err(err) => tracing::warn!(%run_id, %task_id, error = %err, "sequential top-down decompose skipped"),
            }
            let _ = recompile_and_replan_run(state, run_id, &still_decomposing).await;
        }
    } else {
        let sem = Arc::new(Semaphore::new(max_parallel_decomposes_from_env()));
        let mut join_set: JoinSet<(String, LokiroResult<DecomposeTaskOutcome>)> = JoinSet::new();
        for (task_id, requested, hint, job_id) in queued {
            let (sem_c, st, ws, rid, ov) = (Arc::clone(&sem), state.clone(), ws_id.to_string(), run_id.to_string(), run_override.clone());
            join_set.spawn(async move {
                let _permit = sem_c.acquire_owned().await;
                (task_id.clone(), decompose_task_top_down_in_run(&st, &ws, Some(&rid), &task_id, requested, hint.as_deref(), use_mock, ov.as_ref(), Some(job_id)).await)
            });
        }
        while let Some(join_res) = join_set.join_next().await {
            match join_res {
                Ok((tid, dec_res)) => {
                    still_decomposing.remove(&tid);
                    match dec_res { Ok(o) => total_created += o.created_tasks.len(), Err(err) => tracing::warn!(%run_id, task_id = %tid, error = %err, "parallel top-down decompose skipped") }
                    if let Ok(latest) = state.store.get_run(run_id).await && !is_active_run_status(latest.status) { join_set.abort_all(); break; }
                    let _ = recompile_and_replan_run(state, run_id, &still_decomposing).await;
                    dispatch_run_for_mode(state, run_id, mode, "decompose_incremental").await;
                }
                Err(err) => tracing::warn!(%run_id, error = %err, "decompose task join error"),
            }
        }
    }
    let _ = state.store.set_run_decomposing(run_id, false).await;
    let _ = state.store.advance_run(run_id).await;
    let _ = state.store.append_audit_event(ws_id, Some(run_id), None, None, "run.decomposing_completed", "system", json!({ "created_subtasks": total_created })).await;
    dispatch_run_for_mode(state, run_id, mode, "decompose_completed").await;
    Ok(total_created)
}

/// Performs Top-Down planning & decomposition on a human-defined task node, creating up to [`MAX_CHILDREN_PER_PARENT`] (3) agent-authored child cases.
pub async fn decompose_task_top_down(
    state: &AppState, workspace_id: &str, parent_task_id: &str, requested_count: Option<usize>, hint: Option<&str>, use_mock: bool, override_cfg: Option<&OrchestratorModelOverride>,
) -> LokiroResult<DecomposeTaskOutcome> {
    decompose_task_top_down_in_run(state, workspace_id, None, parent_task_id, requested_count, hint, use_mock, override_cfg, None).await
}

/// Decomposes multiple human-created tasks concurrently (up to `MAX_PARALLEL_DECOMPOSES`).
#[allow(clippy::too_many_arguments)]
pub async fn decompose_tasks_batch(
    state: &AppState, workspace_id: &str, task_ids: &[String], max_subtasks: Option<usize>, hint: Option<&str>, use_mock: bool, override_cfg: Option<&OrchestratorModelOverride>, max_parallel: Option<usize>,
) -> LokiroResult<BatchDecomposeOutcome> {
    let _ = state.store.get_workspace(workspace_id).await?;
    let (mut unique_ids, mut seen) = (Vec::new(), HashSet::new());
    for tid in task_ids { let c = tid.trim(); if !c.is_empty() && seen.insert(c.to_string()) { unique_ids.push(c.to_string()); } }
    let (total_requested, max_cap) = (unique_ids.len(), max_parallel_decomposes_from_env());
    let sem = Arc::new(Semaphore::new(max_parallel.unwrap_or(max_cap).clamp(1, max_cap)));
    let mut join_set: JoinSet<(usize, String, LokiroResult<DecomposeTaskOutcome>)> = JoinSet::new();
    for (idx, tid) in unique_ids.into_iter().enumerate() {
        let (sem_c, st, ws, h, ov) = (Arc::clone(&sem), state.clone(), workspace_id.to_string(), hint.map(ToString::to_string), override_cfg.cloned());
        join_set.spawn(async move { let _p = sem_c.acquire_owned().await; (idx, tid.clone(), decompose_task_top_down(&st, &ws, &tid, max_subtasks, h.as_deref(), use_mock, ov.as_ref()).await) });
    }
    let (mut ordered, mut succeeded, mut failed) = (Vec::with_capacity(total_requested), 0usize, 0usize);
    while let Some(joined) = join_set.join_next().await {
        match joined {
            Ok((idx, task_id, Ok(o))) => { succeeded += 1; ordered.push((idx, BatchDecomposeItemOutcome { task_id, status: "succeeded".into(), outcome: Some(o), error: None })); }
            Ok((idx, task_id, Err(e))) => { failed += 1; ordered.push((idx, BatchDecomposeItemOutcome { task_id, status: "failed".into(), outcome: None, error: Some(e.to_string()) })); }
            Err(e) => { failed += 1; ordered.push((usize::MAX, BatchDecomposeItemOutcome { task_id: String::new(), status: "failed".into(), outcome: None, error: Some(e.to_string()) })); }
        }
    }
    ordered.sort_by_key(|(idx, _)| *idx);
    Ok(BatchDecomposeOutcome { workspace_id: workspace_id.into(), total_requested, succeeded, failed, results: ordered.into_iter().map(|(_, i)| i).collect() })
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn decompose_task_top_down_in_run(
    state: &AppState, workspace_id: &str, run_id: Option<&str>, parent_task_id: &str, requested_count: Option<usize>, hint: Option<&str>, use_mock: bool, override_cfg: Option<&OrchestratorModelOverride>, precreated_job_id: Option<String>,
) -> LokiroResult<DecomposeTaskOutcome> {
    let job_id = if let Some(id) = precreated_job_id { id } else {
        if state.store.has_active_runtime_job_for_task(parent_task_id, RuntimeJobKind::Decompose).await? { return Err(LokiroError::Conflict(format!("task '{parent_task_id}' is already being decomposed"))); }
        state.store.create_runtime_job(make_decompose_job(workspace_id, run_id, parent_task_id, RuntimeJobStatus::Running, override_cfg, json!({ "requested_count": requested_count, "hint": hint, "use_mock": use_mock }))).await?.id
    };
    let result = decompose_task_top_down_inner(state, workspace_id, run_id, parent_task_id, requested_count, hint, use_mock, override_cfg, &job_id).await;
    match &result {
        Ok(_) => { let _ = state.store.finish_runtime_job(&job_id, RuntimeJobStatus::Completed, None).await; }
        Err(err) => { let _ = state.store.finish_runtime_job(&job_id, RuntimeJobStatus::Failed, Some(&err.to_string())).await; }
    }
    result
}

#[allow(clippy::too_many_arguments)]
async fn decompose_task_top_down_inner(
    state: &AppState, workspace_id: &str, run_id: Option<&str>, parent_task_id: &str, requested_count: Option<usize>, hint: Option<&str>, use_mock: bool, override_cfg: Option<&OrchestratorModelOverride>, job_id: &str,
) -> LokiroResult<DecomposeTaskOutcome> {
    let workspace = state.store.get_workspace(workspace_id).await?;
    let mut parent = state.store.get_task(parent_task_id).await?;
    if parent.workspace_id != workspace_id { return Err(LokiroError::NotFound(format!("task '{parent_task_id}' in workspace '{workspace_id}'"))); }
    if parent.created_by_type != TaskAuthorType::Human { return Err(LokiroError::PolicyViolation(format!("agents may only decompose human-created tasks (max 1 layer under human nodes); '{parent_task_id}' was created by an agent"))); }
    let existing_count = state.store.count_task_children(workspace_id, parent_task_id).await?;
    if existing_count >= MAX_CHILDREN_PER_PARENT { return Err(LokiroError::PolicyViolation(format!("task '{parent_task_id}' already has {existing_count} child nodes (max {MAX_CHILDREN_PER_PARENT} per layer)"))); }
    let target_count = requested_count.unwrap_or(MAX_CHILDREN_PER_PARENT - existing_count).clamp(1, MAX_CHILDREN_PER_PARENT - existing_count);
    let workspace_root = Path::new(&workspace.root_path);
    if parent.isolation_mode == IsolationMode::SharedLock && is_git_repo_with_head(workspace_root).await
        && let Ok(up) = state.store.update_task(parent_task_id, TaskUpdatePatch { isolation_mode: Some(IsolationMode::GitWorktree), expected_version: Some(parent.version), ..Default::default() }).await
    { parent = up; }

    let binding = resolve_live_binding(state, workspace_id, workspace_root, &parent, override_cfg).await;
    let agent_id = format!("planner-{}-{}", binding.provider.as_str(), short_id(parent_task_id));

    if use_mock || binding.provider == AgentProvider::Mock {
        let audit = DecomposeAuditCtx { workspace_id, run_id, parent_task_id, agent_id: &agent_id, provider: AgentProvider::Mock, transport: binding.transport, telemetry: &binding.telemetry };
        audit.emit(state, "task.decompose_dispatched", "system", None, json!({})).await;
        let (mut created_tasks, mut created_edges) = (Vec::new(), Vec::new());
        let summary = format!("Created {target_count} bottom-level optimization case(s) under '{}'. Ready for Bottom-Up execution.", parent.title);
        let (base_title, iso) = (compact_readable_title(&parent.title, 28), if parent.isolation_mode == IsolationMode::ReadOnly { IsolationMode::ReadOnly } else { IsolationMode::GitWorktree });
        for idx in 1..=target_count {
            let ord = existing_count + idx;
            let mut meta = inherit_parent_metadata(&parent.metadata);
            meta.extend([("case_index".into(), json!(ord)), ("decomposition_summary".into(), json!(summary)), ("shared_context_group".into(), json!(parent_task_id))]);
            let desc = format!("Top-down decomposed optimization case #{ord} for '{}'.{}", parent.title, hint.map(|h| format!(" Focus: {h}")).unwrap_or_default());
            let (t, e) = audit.create_subtask(state, None, &parent, format!("{base_title} — Case {ord}"), desc, parent.priority, iso, parent.write_scope.clone(), parent.read_scope.clone(), meta).await?;
            created_tasks.push(t); created_edges.push(e);
        }
        merge_task_metadata(state, parent_task_id, &[("decomposition_summary", json!(summary))]).await;
        let sibling_ids: Vec<String> = created_tasks.iter().map(|t| t.id.clone()).collect();
        for ct in &mut created_tasks {
            merge_task_metadata(state, &ct.id, &[("sibling_task_ids", json!(sibling_ids))]).await;
            if let Ok(r) = state.store.get_task(&ct.id).await { *ct = r; }
        }
        let remaining_child_slots = MAX_CHILDREN_PER_PARENT.saturating_sub(state.store.count_task_children(workspace_id, parent_task_id).await?);
        audit.emit(state, "task.decompose_completed", &format!("agent:{agent_id}"), None, json!({ "created_count": created_tasks.len(), "remaining_child_slots": remaining_child_slots, "summary": summary })).await;
        let (mock_model, est_in) = (binding.model.clone().unwrap_or_else(|| "mock-planner".into()), (estimate_tokens(&parent.description) as u64).max(600));
        let cache_read = est_in * 70 / 100;
        let _ = state.store.record_llm_usage(LlmUsageRecord {
            id: String::new(), workspace_id: workspace_id.into(), run_id: run_id.map(Into::into), task_id: Some(parent_task_id.into()), step_id: Some(format!("decompose-{}", short_id(parent_task_id))),
            agent_id: Some(agent_id), provider: AgentProvider::Mock, transport: AgentTransport::InProcess, model: mock_model.clone(), phase: "decomposing".into(), input_tokens: est_in.saturating_sub(cache_read),
            cache_read_tokens: cache_read, cache_write_tokens: 0, output_tokens: 280, thinking_tokens: 80, context_window: Some(default_context_window(&mock_model)), context_used_tokens: Some(est_in.saturating_add(280)),
            ttft_ms: Some(150), streaming_ms: Some(250), duration_ms: 420, tool_calls_count: created_tasks.len() as u64, tool_exec_ms: 25, cost_usd: None, cache_savings_usd: None, estimated: true, metadata: json!({ "created_count": created_tasks.len() }), created_at: Utc::now(),
        }).await;
        return Ok(DecomposeTaskOutcome { parent_task_id: parent_task_id.into(), created_tasks, created_edges, remaining_child_slots, summary });
    }

    let Some(adapter) = binding.adapter else {
        return Err(LokiroError::Runtime(binding.fallback_reason.unwrap_or_else(|| "No live runtime adapter available for AI decomposition; pass use_mock=true or connect an agent runtime.".into())));
    };
    let (all_tasks_before, all_edges_before, docs) = (state.store.list_tasks(workspace_id, None).await?, state.store.list_edges(workspace_id).await?, state.store.list_context_docs(workspace_id).await?);
    let existing_children_ids: HashSet<String> = all_tasks_before.iter().filter(|t| t.parent_task_id.as_deref() == Some(parent_task_id)).map(|t| t.id.clone()).collect();
    let prefix_bundle = build_static_context_prefix(workspace_id, Some(&workspace.name), state.http_port, Some(workspace_root), &docs, &parent, &all_tasks_before, &all_edges_before, None);
    let (system_prefix, mut seen_doc_versions) = (prefix_bundle.system_prefix, prefix_bundle.pinned_doc_versions.clone());
    let scoped_docs = build_context_packet(&parent, run_id, &docs, Vec::new(), Vec::new(), Vec::new(), None).scoped_docs;
    let scoped_docs_section = if scoped_docs.is_empty() { String::new() } else {
        format!("\n\n## Scoped Context Docs\n{}", scoped_docs.iter().map(|d| { seen_doc_versions.insert(d.id.clone(), d.version); format!("### {} ({})\n{}", d.title, d.slug, d.content) }).collect::<Vec<_>>().join("\n\n"))
    };
    let antigravity_mcp_note = if binding.transport == AgentTransport::AntigravityConversation {
        format!("\n7. IMPORTANT (Antigravity Conversation Mode): `ConversationService` only returns a short summary, so you MUST register every child task via MCP tool `task_create_subtask(workspace_id=\"{workspace_id}\", parent_task_id=\"{parent_task_id}\", agent_id=\"{agent_id}\", ...)` using the `lokiro` MCP endpoint `http://127.0.0.1:{}/mcp`.", state.http_port)
    } else { String::new() };

    let delta_prompt = format!(
        "You are performing Top-Down planning & decomposition in Lokiro for human-created task `{parent_task_id}` (Workspace `{workspace_id}`).\n\
         Parent Title: {title}\nParent Description: {desc}\n\
         Existing children: {existing_count} / {MAX_CHILDREN_PER_PARENT} (you may create at most {target_count} more).\n\
         {hint_line}{scoped_docs_section}\
         \nRules:\n\
         1. Do NOT implement code edits yet — only decompose into concrete bottom-level optimization cases that can later run Bottom-Up.\n\
         2. Maximum {MAX_CHILDREN_PER_PARENT} total children per layer; create at most {target_count} child case(s), strictly one layer under `{parent_task_id}`.\n\
         3. All implementation subtasks MUST use `isolation_mode=\"git_worktree\"` (each subtask runs inside its own isolated Git worktree; any merge conflicts on integration will be resolved jointly by both conflicting agents). Assign disjoint `write_scope` globs across siblings when possible so they execute concurrently in parallel worktrees without merge overlap while sharing a byte-stable cacheable context prefix.\n\
         4. Use the Workspace Architecture & Hot-File Map above to name the exact target file paths, key functions/structs, and `write_scope`/`read_scope` globs inside each subtask's description so downstream workers jump straight to target code instead of re-scanning the repository.\n\
         5. Keep every subtask `title` short and scannable (Chinese <= 18 chars or English <= 48 chars): use a crisp verb-object phrase describing the core action. Do NOT copy the parent title, do NOT append crate/module parenthetical suffixes or long comma-separated lists — put all paths, symbols, and acceptance criteria inside `description`.\n\
         6. Either call MCP tool `task_create_subtask(workspace_id=\"{workspace_id}\", parent_task_id=\"{parent_task_id}\", agent_id=\"{agent_id}\", ...)` for each case, OR return JSON strictly matching: {{\"subtasks\": [{{\"title\": \"...\", \"description\": \"...\", \"write_scope\": [\"...\"]}}]}}.{antigravity_mcp_note}",
        title = parent.title, desc = parent.description, hint_line = hint.map(|h| format!("Director Hint: {h}\n")).unwrap_or_default(),
    );
    let exec_mode = match run_id {
        Some(rid) => resolve_run_execution_mode(state, workspace_id, rid).await,
        None => resolve_workspace_execution_mode(state, workspace_id).await,
    };
    let is_sequential = exec_mode.is_sequential_single_window();
    let prior_single_window = if is_sequential && let Some(rid) = run_id {
        load_single_window_session(&state.store, workspace_id, rid)
            .await
            .filter(|s| s.provider == binding.provider && s.transport == binding.transport)
    } else { None };
    let (effective_system_prefix, effective_prefix_sha256) = match prior_single_window.as_ref().and_then(|s| s.frozen_system_prompt.as_ref().map(|p| (p.clone(), s.prefix_sha256.clone()))) {
        Some((frozen, sha)) => { let hash = sha.unwrap_or_else(|| short_sha256(&frozen)); (frozen, hash) }
        None => (system_prefix.clone(), prefix_bundle.prefix_sha256.clone()),
    };
    let decompose_session_continuation = prior_single_window.as_ref().map(|s| SessionContinuation::Resume { session_id: s.conversation_id.clone() });
    let decompose_history = match binding.transport {
        AgentTransport::CodexApi | AgentTransport::GeminiApi => {
            prior_single_window.as_ref().map(|s| s.turns.clone()).unwrap_or_default()
        }
        AgentTransport::AntigravityConversation => {
            prior_single_window.as_ref().map(|s| sanitize_antigravity_fallback_history(&s.turns)).unwrap_or_default()
        }
        _ => Vec::new(),
    };

    let full_prompt = format!("{effective_system_prefix}\n\n{delta_prompt}");
    let effective_prompt = match binding.transport {
        AgentTransport::CodexApi | AgentTransport::GeminiApi | AgentTransport::AntigravityConversation => delta_prompt,
        AgentTransport::CodexExec | AgentTransport::CodexAppServer if decompose_session_continuation.is_some() => delta_prompt,
        _ => full_prompt.clone(),
    };
    let audit = DecomposeAuditCtx { workspace_id, run_id, parent_task_id, agent_id: &agent_id, provider: binding.provider, transport: binding.transport, telemetry: &binding.telemetry };
    audit.emit(state, "task.decompose_dispatched", "system", None, json!({ "execution_mode": exec_mode })).await;

    let (events_tx, events_rx) = mpsc::channel(32);
    let runtime_telemetry = Arc::new(tokio::sync::Mutex::new(RuntimeTelemetryState::new(binding.telemetry.clone())));
    let events_handle = spawn_adapter_event_relay(state.store.clone(), workspace_id.into(), run_id.map(Into::into), parent_task_id.into(), agent_id.clone(), "decomposing", TelemetryRelayContext { transport: binding.transport, shared: runtime_telemetry.clone(), sync_agent_metadata: false, job_ids: vec![job_id.into()] }, false, events_rx);
    let (step_id, mut decompose_meta) = (format!("decompose-{}", short_id(parent_task_id)), parent.metadata.clone());
    let resolved_ws_root = enrich_workspace_exec_metadata(state, &mut decompose_meta, workspace_id, workspace_root).await;
    if let Some(obj) = decompose_meta.as_object_mut() {
        obj.insert("fallback_full_prompt".into(), json!(full_prompt));
    }
    let ctx = ExecutionContext {
        workspace_id: workspace_id.into(), run_id: run_id.map(Into::into), step_id: step_id.clone(), agent_id: agent_id.clone(), task: parent.clone(),
        workspace_root: resolved_ws_root.clone(), working_dir: resolved_ws_root, mcp_server_url: Some(format!("http://127.0.0.1:{}/mcp", state.http_port)),
        prompt: effective_prompt.clone(), system_prompt: Some(effective_system_prefix.clone()), session_continuation: decompose_session_continuation,
        cache_key: Some(lokiro_core::derive_prompt_cache_key(workspace_id, &effective_prefix_sha256)),
        conversation_history: decompose_history, model: binding.telemetry.adapter_model.clone(), effort: binding.effort, approval_handler: None, metadata: decompose_meta,
    };

    let outcome = match adapter.execute(ctx, events_tx).await {
        Ok(o) => { let _ = events_handle.await; o }
        Err(err) => {
            let _ = events_handle.await;
            let (err_tel, conv_id) = { let g = runtime_telemetry.lock().await; (g.telemetry.clone(), g.conversation_id.clone()) };
            (DecomposeAuditCtx { telemetry: &err_tel, ..audit }).emit(state, "task.decompose_failed", &format!("agent:{agent_id}"), conv_id.as_deref(), json!({ "error": err.to_string() })).await;
            return Err(err);
        }
    };
    let (final_tel, conv_id) = { let mut g = runtime_telemetry.lock().await; g.merge_outcome(&outcome); (g.telemetry.clone(), g.conversation_id.clone()) };
    record_antigravity_project_outcome(state, workspace_id, run_id, Some(parent_task_id), Some(&agent_id), "decomposing", &outcome).await;
    record_step_usage(state, workspace_id, run_id, Some(parent_task_id), Some(&step_id), Some(&agent_id), binding.provider, binding.transport, final_tel.effective_model.as_deref(), "decomposing", &full_prompt, &outcome).await;

    finalize_decompose_outcome(FinalizeDecomposeParams {
        state, workspace_id, run_id, parent: &parent, agent_id: &agent_id, provider: binding.provider, transport: binding.transport, telemetry: &final_tel,
        conversation_id: conv_id, generated_title: extract_generated_title_from_outcome(&outcome), summary: outcome.summary, prompt_text: Some(effective_prompt),
        system_prefix: Some(effective_system_prefix), prefix_sha256: Some(effective_prefix_sha256), seen_doc_versions, existing_children_ids, target_count, recovered: false,
    }).await
}

pub(super) struct FinalizeDecomposeParams<'a> {
    pub(super) state: &'a AppState, pub(super) workspace_id: &'a str, pub(super) run_id: Option<&'a str>, pub(super) parent: &'a TaskNode,
    pub(super) agent_id: &'a str, pub(super) provider: AgentProvider, pub(super) transport: AgentTransport, pub(super) telemetry: &'a ModelTelemetrySpec,
    pub(super) conversation_id: Option<String>, pub(super) generated_title: Option<String>, pub(super) summary: String, pub(super) prompt_text: Option<String>,
    pub(super) system_prefix: Option<String>, pub(super) prefix_sha256: Option<String>, pub(super) seen_doc_versions: BTreeMap<String, i64>,
    pub(super) existing_children_ids: HashSet<String>, pub(super) target_count: usize, pub(super) recovered: bool,
}

pub(super) async fn finalize_decompose_outcome(params: FinalizeDecomposeParams<'_>) -> LokiroResult<DecomposeTaskOutcome> {
    let FinalizeDecomposeParams { state, workspace_id, run_id, parent, agent_id, provider, transport, telemetry, conversation_id, generated_title, summary, prompt_text, system_prefix, prefix_sha256, seen_doc_versions, existing_children_ids, target_count, recovered } = params;
    let parent_task_id = parent.id.as_str();
    let audit = DecomposeAuditCtx { workspace_id, run_id, parent_task_id, agent_id, provider, transport, telemetry };
    let (mut created_tasks, mut created_edges) = (Vec::new(), Vec::new());

    let (all_tasks_after, all_edges_after) = (state.store.list_tasks(workspace_id, None).await?, state.store.list_edges(workspace_id).await?);
    for t in all_tasks_after {
        if t.parent_task_id.as_deref() == Some(parent_task_id) && t.status != TaskStatus::Cancelled && !existing_children_ids.contains(&t.id) {
            if let Some(edge) = all_edges_after.iter().find(|e| e.from_task_id == parent_task_id && e.to_task_id == t.id) { created_edges.push(edge.clone()); }
            created_tasks.push(t);
        }
    }
    if created_tasks.is_empty() && !summary.trim().is_empty() && target_count > 0 {
        for spec in parse_planned_subtasks(&summary).into_iter().take(target_count).filter(|s| !s.title.trim().is_empty()) {
            let iso = match spec.isolation_mode { Some(IsolationMode::ReadOnly) => IsolationMode::ReadOnly, _ => IsolationMode::GitWorktree };
            let ws = if spec.write_scope.is_empty() { parent.write_scope.clone() } else { spec.write_scope };
            let (t, e) = audit.create_subtask(state, conversation_id.as_deref(), parent, spec.title, spec.description, spec.priority.unwrap_or(parent.priority), iso, ws, spec.read_scope, inherit_parent_metadata(&parent.metadata)).await?;
            created_tasks.push(t); created_edges.push(e);
        }
    }

    for ct in &mut created_tasks {
        if ct.created_by_type == TaskAuthorType::Agent && !ct.metadata.get("title_manually_edited").and_then(Value::as_bool).unwrap_or(false) && is_overly_long_task_title(&ct.title) {
            let compacted = compact_readable_title(&ct.title, 40);
            if !compacted.is_empty() && compacted != ct.title {
                let mut meta_map = match ct.metadata.clone() { Value::Object(m) => m, _ => serde_json::Map::new() };
                meta_map.entry("original_title".to_string()).or_insert_with(|| json!(ct.title));
                meta_map.insert("title_auto_compacted".into(), json!(true));
                let next_desc = merge_preserved_description(&ct.title, &ct.description, &compacted);
                if let Ok(u) = state.store.update_task(&ct.id, TaskUpdatePatch { title: Some(compacted), description: Some(next_desc), metadata: Some(Value::Object(meta_map)), expected_version: None, ..Default::default() }).await { *ct = u; }
            }
        }
    }

    let exec_mode = match run_id {
        Some(rid) => resolve_run_execution_mode(state, workspace_id, rid).await,
        None => resolve_workspace_execution_mode(state, workspace_id).await,
    };
    let is_sequential = exec_mode.is_sequential_single_window();

    let clean_summary = sanitize_decomposition_summary(&summary, &parent.title, &created_tasks);
    let mut parent_patch = Vec::new();
    if !clean_summary.is_empty() { parent_patch.push(("decomposition_summary", json!(clean_summary))); }
    if let Some(ref cid) = conversation_id {
        push_shared_conv_meta(&mut parent_patch, cid, provider, transport, "decomposition_conversation_id");
        if is_sequential { parent_patch.push(("single_window_conversation_id", json!(cid))); }
    }
    if !parent_patch.is_empty() { merge_task_metadata(state, parent_task_id, &parent_patch).await; }
    if let Some(ref cand) = generated_title { maybe_sync_generated_task_title(&state.store, parent_task_id, cand, "decompose_outcome").await; }

    let sibling_ids: Vec<String> = created_tasks.iter().map(|t| t.id.clone()).collect();
    for ct in &mut created_tasks {
        let mut child_patch = vec![("inherited_parent_title", json!(parent.title)), ("inherited_parent_description", json!(parent.description)), ("shared_context_group", json!(parent_task_id)), ("sibling_task_ids", json!(sibling_ids))];
        if !clean_summary.is_empty() { child_patch.push(("decomposition_summary", json!(clean_summary))); }
        for &k in INHERITED_DECOMPOSE_METADATA_KEYS { if !ct.metadata.get(k).is_some_and(|v| !v.is_null()) && let Some(v) = parent.metadata.get(k) { child_patch.push((k, v.clone())); } }
        if let Some(ref cid) = conversation_id {
            push_shared_conv_meta(&mut child_patch, cid, provider, transport, "parent_conversation_id");
            if is_sequential { child_patch.push(("single_window_conversation_id", json!(cid))); }
        }
        merge_task_metadata(state, &ct.id, &child_patch).await;
        if let Ok(r) = state.store.get_task(&ct.id).await { *ct = r; }
    }

    if let Some(ref cid) = conversation_id {
        let prior_window = if is_sequential && let Some(rid) = run_id {
            load_single_window_session(&state.store, workspace_id, rid).await
        } else { None };
        let mut sess = prior_window.unwrap_or_else(|| new_shared_session(cid.clone(), provider, transport, telemetry.effective_model.clone(), Vec::new()));
        (sess.conversation_id, sess.provider, sess.transport, sess.model) = (cid.clone(), provider, transport, telemetry.effective_model.clone());
        if let Some(pt) = prompt_text { append_session_turn_bounded(&mut sess.turns, pt, if clean_summary.is_empty() { summary.clone() } else { clean_summary.clone() }); }
        if sess.frozen_system_prompt.is_none() { sess.frozen_system_prompt = system_prefix; }
        if sess.prefix_sha256.is_none() { sess.prefix_sha256 = prefix_sha256; }
        sess.seen_doc_versions.extend(seen_doc_versions);
        if !sess.seen_task_ids.iter().any(|id| id == parent_task_id) { sess.seen_task_ids.push(parent_task_id.into()); }
        let seq_tag = format!("decompose:{parent_task_id}");
        if !sess.window_task_sequence.iter().any(|s| s == &seq_tag) { sess.window_task_sequence.push(seq_tag); }
        save_workspace_shared_session(&state.store, workspace_id, run_id, parent_task_id, &sess).await;
        if is_sequential {
            if let Some(rid) = run_id {
                save_single_window_session(&state.store, workspace_id, rid, &sess).await;
            } else {
                let ws_scope = workspace_shared_scope(workspace_id, None);
                save_shared_session(&state.store, &ws_scope, &single_window_workspace_session_key(workspace_id), &sess).await;
            }
        }
    }

    let remaining_child_slots = MAX_CHILDREN_PER_PARENT.saturating_sub(state.store.count_task_children(workspace_id, parent_task_id).await?);
    let outcome_summary = if clean_summary.is_empty() { summary } else { clean_summary };
    audit.emit(state, "task.decompose_completed", &format!("agent:{agent_id}"), conversation_id.as_deref(), json!({ "created_count": created_tasks.len(), "remaining_child_slots": remaining_child_slots, "summary": outcome_summary, "recovered": recovered })).await;
    Ok(DecomposeTaskOutcome { parent_task_id: parent_task_id.into(), created_tasks, created_edges, remaining_child_slots, summary: outcome_summary })
}
