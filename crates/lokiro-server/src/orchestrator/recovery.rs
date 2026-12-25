use super::*;

const DEFAULT_STEP_STALL_TIMEOUT_SECS: u64 = 1200;

pub(super) async fn resolve_antigravity_adapter_for_recovery(state: &AppState) -> Option<AntigravityConversationAdapter> {
    if let Some(ov) = state.antigravity_conversation_override.read().await.as_ref() { return Some(ov.clone()); }
    AntigravityConversationAdapter::from_env()
}

fn is_ag_conv_job(job: &RuntimeJob) -> bool {
    job.transport == Some(AgentTransport::AntigravityConversation) || (job.transport.is_none() && job.conversation_id.is_some())
}

async fn attach_and_drain_events(ag: &AntigravityConversationAdapter, step_id: String, task_id: String, cid: String, model: Option<String>) -> LokiroResult<lokiro_runtime::ExecutionOutcome> {
    let (events_tx, mut events_rx) = mpsc::channel(32);
    let relay = tokio::spawn(async move { while events_rx.recv().await.is_some() {} });
    let res = ag.attach_and_wait(step_id, task_id, cid, model, events_tx).await;
    let _ = relay.await;
    res
}

fn parse_enum_str<T: serde::de::DeserializeOwned>(s: &str) -> Option<T> { serde_json::from_value(Value::String(s.to_string())).ok() }

pub(super) fn extract_conversation_state_and_summary(payload: &Value) -> (&str, String, Option<String>) {
    let conv_state = payload.get("conversation").unwrap_or(payload).get("state");
    let run_state = conv_state.and_then(|s| s.get("runState")).and_then(Value::as_str).unwrap_or("RUN_STATE_IDLE");
    let summary = conv_state.and_then(|s| s.get("summary")).and_then(Value::as_str).map(str::trim).unwrap_or("").to_string();
    (run_state, summary, AntigravityConversationAdapter::extract_conversation_model(payload))
}

async fn reconstruct_legacy_run_state_if_needed(state: &AppState, run: &lokiro_core::WorkflowRun) -> LokiroResult<RunRuntimeState> {
    if let Some(existing) = state.store.get_run_runtime_state(&run.id).await? { return Ok(existing); }
    let events = state.store.list_timeline(&run.workspace_id, Some(&run.id), None, None, Some(500)).await?;
    let (mut dispatch_mode, mut decomposing) = (RunDispatchMode::None, false);
    #[derive(Default)]
    struct LegacyTrack { provider: Option<AgentProvider>, transport: Option<AgentTransport>, agent_id: Option<String>, conversation_id: Option<String>, model: Option<String> }
    let (mut open_decomposes, mut step_convs) = (HashMap::<String, LegacyTrack>::new(), HashMap::<String, (Option<AgentProvider>, Option<AgentTransport>, String, Option<String>)>::new());

    for ev in &events {
        let p = ev.payload.get("provider").and_then(Value::as_str).and_then(parse_enum_str);
        let t = ev.payload.get("transport").and_then(Value::as_str).and_then(parse_enum_str);
        match ev.event_type.as_str() {
            "orchestrator.mock_dispatched" => dispatch_mode = RunDispatchMode::Mock,
            "orchestrator.step_dispatched" => dispatch_mode = RunDispatchMode::Live,
            "run.decomposing_started" => {
                decomposing = true;
                match ev.payload.get("mode").and_then(Value::as_str) {
                    Some("mock") => dispatch_mode = RunDispatchMode::Mock,
                    Some("live") => dispatch_mode = RunDispatchMode::Live,
                    _ if dispatch_mode == RunDispatchMode::None => dispatch_mode = RunDispatchMode::Live,
                    _ => {}
                }
            }
            "run.decomposing_completed" | "run.cancelled" | "run.failed" | "run.completed" => decomposing = false,
            "task.decompose_dispatched" => {
                let model = ev.payload.get("effective_model").or_else(|| ev.payload.get("requested_model")).and_then(Value::as_str).map(ToString::to_string);
                if p == Some(AgentProvider::Mock) { dispatch_mode = RunDispatchMode::Mock; } else if dispatch_mode == RunDispatchMode::None { dispatch_mode = RunDispatchMode::Live; }
                if let Some(tid) = ev.task_id.as_ref() { open_decomposes.insert(tid.clone(), LegacyTrack { provider: p, transport: t, agent_id: ev.agent_id.clone(), conversation_id: None, model }); }
            }
            "task.conversation_state" => {
                let (Some(tid), Some(cid)) = (ev.task_id.as_ref(), read_nonempty_json_str(&ev.payload, "conversation_id")) else { continue; };
                let model = ev.payload.get("resolved_model").or_else(|| ev.payload.get("effective_model")).and_then(Value::as_str).map(ToString::to_string);
                if ev.payload.get("phase").and_then(Value::as_str) == Some("decomposing") || open_decomposes.contains_key(tid) {
                    let e = open_decomposes.entry(tid.clone()).or_default();
                    (e.conversation_id, e.provider, e.transport, e.model, e.agent_id) = (Some(cid), e.provider.or(p), e.transport.or(t), e.model.take().or(model), e.agent_id.take().or_else(|| ev.agent_id.clone()));
                } else { step_convs.insert(tid.clone(), (p, t, cid, model)); }
            }
            "task.decompose_completed" | "task.decompose_failed" => { if let Some(tid) = ev.task_id.as_ref() { open_decomposes.remove(tid); } }
            _ => {}
        }
    }

    let persisted = state.store.upsert_run_runtime_state(RunRuntimeState {
        run_id: run.id.clone(), workspace_id: run.workspace_id.clone(), dispatch_mode, decomposing,
        override_provider: None, override_model: None, override_effort: None, recovery_attempts: 0, last_error: None, updated_at: Utc::now(),
    }).await?;

    if decomposing {
        for (tid, tr) in open_decomposes {
            if !state.store.has_active_runtime_job_for_task(&tid, RuntimeJobKind::Decompose).await? {
                let mut job = new_runtime_job(&run.workspace_id, Some(&run.id), &tid, RuntimeJobKind::Decompose, RuntimeJobStatus::Running, json!({ "legacy_reconstructed": true }));
                (job.provider, job.transport, job.agent_id, job.conversation_id, job.model) = (tr.provider, tr.transport, tr.agent_id, tr.conversation_id, tr.model);
                let _ = state.store.create_runtime_job(job).await;
            }
        }
    }
    for step in state.store.list_run_steps(&run.id).await? {
        if matches!(step.status, TaskStatus::Claimed | TaskStatus::Running) && !state.store.has_active_runtime_job_for_task(&step.task_id, RuntimeJobKind::Step).await?
            && let Some((provider, transport, cid, model)) = step_convs.remove(&step.task_id)
        {
            let mut job = new_runtime_job(&run.workspace_id, Some(&run.id), &step.task_id, RuntimeJobKind::Step, RuntimeJobStatus::Running, json!({ "legacy_reconstructed": true }));
            (job.provider, job.transport, job.agent_id, job.conversation_id, job.model) = (provider, transport, step.agent_id, Some(cid), model);
            let _ = state.store.create_runtime_job(job).await;
        }
    }
    Ok(persisted)
}

pub(super) async fn recompile_and_replan_run(state: &AppState, run_id: &str, blocked_task_ids: &HashSet<String>) -> LokiroResult<()> {
    let run = state.store.get_run(run_id).await?;
    let ws_id = run.workspace_id.as_str();
    let (tasks, edges, docs) = (state.store.list_tasks(ws_id, None).await?, state.store.list_edges(ws_id).await?, state.store.list_context_docs(ws_id).await?);
    let new_plan = compile_workflow_with_docs(&tasks, &edges, &docs, &run.compiled_plan.entry_task_ids, &CompileOptions { entry_task_ids: run.compiled_plan.entry_task_ids.clone(), include_pinned_context: true })?;
    state.store.replan_run_preserving_progress(run_id, new_plan, blocked_task_ids).await?;
    Ok(())
}

struct ReattachDecomposeItem { job: RuntimeJob, parent: TaskNode, cid: String, existing_ids: HashSet<String>, target_count: usize }
enum DecomposeRecoveryOutcome { Finalized(usize), Reattach(Box<ReattachDecomposeItem>), Retry(Box<RuntimeJob>), Failed }

struct RecoveredDecomposeSpec<'a> {
    workspace_id: &'a str, run_id: Option<&'a str>, job: &'a RuntimeJob, parent: &'a TaskNode, agent_id: &'a str,
    model: Option<String>, conversation_id: Option<String>, generated_title: Option<String>, summary: String, existing_ids: HashSet<String>, target_count: usize,
}

async fn finalize_recovered_decompose(state: &AppState, spec: RecoveredDecomposeSpec<'_>) -> LokiroResult<usize> {
    let (provider, transport) = (spec.job.provider.unwrap_or(AgentProvider::Antigravity), spec.job.transport.unwrap_or(AgentTransport::AntigravityConversation));
    let telemetry = resolve_model_telemetry(provider, transport, spec.model, spec.job.effort);
    let outcome = finalize_decompose_outcome(FinalizeDecomposeParams {
        state, workspace_id: spec.workspace_id, run_id: spec.run_id, parent: spec.parent, agent_id: spec.agent_id, provider, transport, telemetry: &telemetry,
        conversation_id: spec.conversation_id, generated_title: spec.generated_title, summary: spec.summary, prompt_text: None, system_prefix: None, prefix_sha256: None,
        seen_doc_versions: BTreeMap::new(), existing_children_ids: spec.existing_ids, target_count: spec.target_count, recovered: true,
    }).await?;
    let _ = state.store.finish_runtime_job(&spec.job.id, RuntimeJobStatus::Completed, None).await;
    Ok(outcome.created_tasks.len())
}

async fn reattach_and_finalize_decompose(state: &AppState, ag: &AntigravityConversationAdapter, item: ReattachDecomposeItem, workspace_id: &str, run_id: Option<&str>) -> usize {
    let provider = item.job.provider.unwrap_or(AgentProvider::Antigravity);
    let agent_id = item.job.agent_id.clone().unwrap_or_else(|| format!("planner-{}-{}", provider.as_str(), short_id(&item.job.task_id)));
    let step_id = format!("decompose-{}", short_id(&item.job.task_id));
    let res = match attach_and_drain_events(ag, step_id, item.job.task_id.clone(), item.cid.clone(), item.job.model.clone()).await {
        Ok(outcome) => finalize_recovered_decompose(state, RecoveredDecomposeSpec {
            workspace_id, run_id, job: &item.job, parent: &item.parent, agent_id: &agent_id,
            model: extract_outcome_effective_model(&outcome).or_else(|| item.job.model.clone()), conversation_id: Some(item.cid),
            generated_title: extract_generated_title_from_outcome(&outcome), summary: outcome.summary, existing_ids: item.existing_ids, target_count: item.target_count,
        }).await,
        Err(err) => Err(err),
    };
    match res {
        Ok(created) => created,
        Err(err) => { let _ = state.store.finish_runtime_job(&item.job.id, RuntimeJobStatus::Failed, Some(&err.to_string())).await; 0 }
    }
}

async fn recover_decomposing_job_sync_or_queue(
    state: &AppState, job: &RuntimeJob, workspace_id: &str, run_id: Option<&str>, ag_adapter: Option<&AntigravityConversationAdapter>,
) -> LokiroResult<DecomposeRecoveryOutcome> {
    let parent = match state.store.get_task(&job.task_id).await {
        Ok(t) => t,
        Err(err) => { let _ = state.store.finish_runtime_job(&job.id, RuntimeJobStatus::Failed, Some(&err.to_string())).await; return Ok(DecomposeRecoveryOutcome::Failed); }
    };
    let existing_ids: HashSet<String> = job.payload_json.get("existing_children_ids").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(ToString::to_string).collect()).unwrap_or_default();
    let current_child_count = state.store.count_task_children(workspace_id, &job.task_id).await.unwrap_or(0);
    let (provider, transport) = (job.provider.unwrap_or(AgentProvider::Antigravity), job.transport.unwrap_or(AgentTransport::AntigravityConversation));
    let agent_id = job.agent_id.clone().unwrap_or_else(|| format!("planner-{}-{}", provider.as_str(), short_id(&job.task_id)));

    // Case A: Children already exist.
    if current_child_count >= MAX_CHILDREN_PER_PARENT
        || (!existing_ids.is_empty() && current_child_count > existing_ids.len())
        || (job.payload_json.get("legacy_reconstructed").and_then(Value::as_bool).unwrap_or(false) && current_child_count > 0)
    {
        let (mut summary, mut resolved_model) = (parent.metadata.get("decomposition_summary").and_then(Value::as_str).unwrap_or("").to_string(), job.model.clone());
        if let (Some(ag), Some(cid)) = (ag_adapter, job.conversation_id.as_deref()) && let Ok(conv) = ag.get_conversation(cid).await {
            let (_, conv_summary, conv_model) = extract_conversation_state_and_summary(&conv);
            if summary.is_empty() && !conv_summary.is_empty() { summary = conv_summary; }
            if conv_model.is_some() { resolved_model = conv_model; }
        }
        if summary.is_empty() { summary = format!("Recovered completed decomposition for '{}' with {} existing child task(s).", parent.title, current_child_count); }
        let effective_existing = if existing_ids.is_empty() {
            state.store.list_tasks(workspace_id, None).await.unwrap_or_default().into_iter().filter(|t| t.parent_task_id.as_deref() == Some(parent.id.as_str()) && t.created_by_type == TaskAuthorType::Human).map(|t| t.id).collect()
        } else { existing_ids };
        let created = finalize_recovered_decompose(state, RecoveredDecomposeSpec {
            workspace_id, run_id, job, parent: &parent, agent_id: &agent_id, model: resolved_model,
            conversation_id: job.conversation_id.clone(), generated_title: None, summary, existing_ids: effective_existing, target_count: 0,
        }).await?;
        return Ok(DecomposeRecoveryOutcome::Finalized(created));
    }

    // Case B: Antigravity ConversationService re-attach check.
    if is_ag_conv_job(job) && let (Some(ag), Some(cid)) = (ag_adapter, job.conversation_id.as_deref()) && let Ok(conv) = ag.get_conversation(cid).await {
        let (run_state, summary, resolved_model) = extract_conversation_state_and_summary(&conv);
        let remaining = MAX_CHILDREN_PER_PARENT.saturating_sub(current_child_count);
        let target_count = job.payload_json.get("target_count").and_then(Value::as_u64).map(|v| (v as usize).min(remaining)).unwrap_or(remaining);
        if run_state == "RUN_STATE_IDLE" {
            let created = finalize_recovered_decompose(state, RecoveredDecomposeSpec {
                workspace_id, run_id, job, parent: &parent, agent_id: &agent_id, model: resolved_model.or(job.model.clone()),
                conversation_id: Some(cid.to_string()), generated_title: extract_generated_title_from_conversation(&conv), summary, existing_ids, target_count,
            }).await?;
            return Ok(DecomposeRecoveryOutcome::Finalized(created));
        }
        if run_state == "RUN_STATE_RUNNING" {
            return Ok(DecomposeRecoveryOutcome::Reattach(Box::new(ReattachDecomposeItem { job: job.clone(), parent, cid: cid.to_string(), existing_ids, target_count })));
        }
    }

    // Case C: Interrupted without re-attachable live conversation -> mark Failed and check retry cap.
    let _ = state.store.finish_runtime_job(&job.id, RuntimeJobStatus::Failed, Some("interrupted by server restart")).await;
    if state.store.count_runtime_jobs_for_task(run_id, &job.task_id, RuntimeJobKind::Decompose).await? < MAX_RECOVERY_ATTEMPTS {
        Ok(DecomposeRecoveryOutcome::Retry(Box::new(job.clone())))
    } else {
        let _ = state.store.append_audit_event(workspace_id, run_id, Some(&job.task_id), Some(&agent_id), "task.decompose_failed", "system:recovery", json!({ "provider": provider, "transport": transport, "conversation_id": job.conversation_id, "error": "recovery attempt limit exceeded", "recovered": true })).await;
        Ok(DecomposeRecoveryOutcome::Failed)
    }
}

fn step_stall_timeout() -> Duration {
    std::env::var("LOKIRO_STEP_STALL_TIMEOUT_SECS").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|&s| s > 0).map(Duration::from_secs).unwrap_or_else(|| Duration::from_secs(DEFAULT_STEP_STALL_TIMEOUT_SECS))
}

async fn finish_decomposing_recovery(state: &AppState, workspace_id: &str, run_id: &str, total_created: usize) {
    let _ = state.store.set_run_decomposing(run_id, false).await;
    let _ = state.store.advance_run(run_id).await;
    let _ = state.store.append_audit_event(workspace_id, Some(run_id), None, None, "run.decomposing_completed", "system:recovery", json!({ "created_subtasks": total_created, "recovered": true })).await;
}

async fn reconcile_and_finish_step_job(state: &AppState, run: &lokiro_core::WorkflowRun, task: &TaskNode, agent_id: &str, summary: &str, job_id: &str) {
    let wt_pair = take_pending_worktree_merge_item(&state.store, &run.id, &task.id).await.map(|p| (p.worktree, p.target_branch));
    match reconcile_task_outcome(state, &run.workspace_id, &run.id, &run.compiled_plan, task, agent_id, summary, wt_pair).await {
        Ok(()) => { let _ = state.store.finish_runtime_job(job_id, RuntimeJobStatus::Completed, None).await; }
        Err(err) => { let _ = state.store.finish_runtime_job(job_id, RuntimeJobStatus::Failed, Some(&err.to_string())).await; }
    }
}

async fn maybe_spawn_turbo_sweep(state: &AppState, workspace_id: &str, run_id: &str, skip_in_flight: bool) {
    if !is_run_turbo_mode(state, workspace_id, run_id).await { return; }
    for app in state.store.list_approvals(workspace_id, Some(ApprovalStatus::Pending)).await.unwrap_or_default() {
        if app.run_id.as_deref() == Some(run_id) && is_turbo_reviewable_kind(app.kind) && !is_dialogue_escalation_approval(&app) && !state.is_turbo_approval_escalated(&app.id).await
            && (!skip_in_flight || !state.in_flight_turbo_reviews.lock().await.contains(&app.id))
        {
            let (st, rid) = (state.clone(), run_id.to_string());
            tokio::spawn(async move { sweep_turbo_pending_approvals_for_run(&st, &rid).await; });
            break;
        }
    }
}

/// Triggers idempotent crash/error recovery for a single workflow `run_id`.
pub async fn recover_run(state: &AppState, run_id: &str) -> LokiroResult<RecoveryReport> { recover_run_with_options(state, run_id, false).await }

/// Triggers crash/error recovery for `run_id`. When `force == true`, aborts hung workers,
/// checkpoints dirty worktrees, reopens terminal/paused runs, resets steps, and re-dispatches.
pub async fn recover_run_with_options(state: &AppState, run_id: &str, force: bool) -> LokiroResult<RecoveryReport> {
    let recover_lock = state.parent_session_lock("__recover_run__".to_string(), run_id.to_string()).await;
    let _recover_guard = recover_lock.lock_owned().await;
    let (mut report, mut force_aborted_tasks) = (RecoveryReport::default(), Vec::new());

    if force {
        let aborted_decompose = {
            let mut active = state.active_runs.write().await;
            active.retain(|_, h| !h.is_finished());
            active.remove(run_id).is_some_and(|h| { let r = !h.is_finished(); h.abort(); r })
        };
        force_aborted_tasks = state.abort_in_flight_run_steps(run_id).await;
        report.aborted_stalled_steps += force_aborted_tasks.len() + usize::from(aborted_decompose && force_aborted_tasks.is_empty());
        checkpoint_run_pending_worktrees(state, run_id, "force_recover").await;
        let _ = state.store.reset_run_recovery_attempts(run_id).await;
        let current_run = state.store.get_run(run_id).await?;
        if matches!(current_run.status, lokiro_core::RunStatus::Paused | lokiro_core::RunStatus::Failed | lokiro_core::RunStatus::Cancelled) {
            let _ = state.store.reopen_run_for_resume(run_id, "human_director:force_recover").await?;
            report.reset_steps += 1;
        }
    } else {
        let mut active = state.active_runs.write().await;
        active.retain(|_, h| !h.is_finished());
        if active.contains_key(run_id) { return Ok(RecoveryReport::default()); }
    }

    let run = state.store.get_run(run_id).await?;
    if !is_active_run_status(run.status) { return Ok(report); }
    let rt_state = reconstruct_legacy_run_state_if_needed(state, &run).await?;
    report.expired_approvals = state.store.expire_orphaned_command_approvals(run_id, "server restarted while awaiting command approval").await?;

    let (mut decompose_jobs, mut step_jobs) = (Vec::new(), Vec::new());
    for job in state.store.list_active_runtime_jobs(Some(run_id)).await? {
        match job.job_kind { RuntimeJobKind::Decompose => decompose_jobs.push(job), RuntimeJobKind::Step | RuntimeJobKind::SharedGroup => step_jobs.push(job) }
    }
    let run_steps = state.store.list_run_steps(run_id).await?;
    if run.status == lokiro_core::RunStatus::Running && !rt_state.decomposing && decompose_jobs.is_empty() && run_steps.is_empty() {
        let _ = state.store.update_run_status(run_id, lokiro_core::RunStatus::Completed, "system:recovery").await?;
        (report.completed_empty_runs, report.recovered_runs) = (1, 1);
        let _ = state.store.append_audit_event(&run.workspace_id, Some(run_id), None, None, "run.recovered", "system:recovery", serde_json::to_value(&report).unwrap_or_else(|_| json!({}))).await;
        return Ok(report);
    }

    let (ag_adapter, run_override, use_mock) = (resolve_antigravity_adapter_for_recovery(state).await, run_model_override(&state.store, run_id).await, rt_state.dispatch_mode == RunDispatchMode::Mock);
    let (mut bg_reattach, mut bg_retry, mut finalized_created_total) = (Vec::new(), Vec::new(), 0usize);

    // 1. Recover interrupted Decompose jobs.
    for job in &decompose_jobs {
        if force && state.store.count_task_children(&run.workspace_id, &job.task_id).await.unwrap_or(0) == 0 {
            let _ = state.store.finish_runtime_job(&job.id, RuntimeJobStatus::Failed, Some("force aborted hung decompose worker")).await;
            report.retried_decomposes += 1;
            bg_retry.push(job.clone());
            continue;
        }
        match recover_decomposing_job_sync_or_queue(state, job, &run.workspace_id, Some(run_id), ag_adapter.as_ref()).await {
            Ok(DecomposeRecoveryOutcome::Finalized(c)) => { finalized_created_total += c; report.finalized_decomposes += 1; }
            Ok(DecomposeRecoveryOutcome::Reattach(item)) => { report.reattached_decomposes += 1; bg_reattach.push(*item); }
            Ok(DecomposeRecoveryOutcome::Retry(j)) => { report.retried_decomposes += 1; bg_retry.push(*j); }
            Ok(DecomposeRecoveryOutcome::Failed) => report.failed_decomposes += 1,
            Err(err) => {
                tracing::warn!(%run_id, job_id = %job.id, error = %err, "failed to recover decompose job");
                let _ = state.store.finish_runtime_job(&job.id, RuntimeJobStatus::Failed, Some(&err.to_string())).await;
                report.failed_decomposes += 1;
            }
        }
    }

    let mut spawned_bg_decompose = false;
    if !bg_reattach.is_empty() || !bg_retry.is_empty() {
        spawned_bg_decompose = true;
        let _ = state.store.set_run_decomposing(run_id, true).await;
        let mut still_decomposing: HashSet<String> = bg_reattach.iter().map(|i| i.job.task_id.clone()).chain(bg_retry.iter().map(|j| j.task_id.clone())).collect();
        let _ = recompile_and_replan_run(state, run_id, &still_decomposing).await;

        let (state_c, ws_id_c, run_id_c, ov_c, ag_bg) = (state.clone(), run.workspace_id.clone(), run.id.clone(), run_override.clone(), ag_adapter.clone());
        let mode = if use_mock { RunDispatchMode::Mock } else { RunDispatchMode::Live };
        let is_sequential_bg = resolve_run_execution_mode(state, &run.workspace_id, &run.id).await.is_sequential_single_window();
        let handle = tokio::spawn(async move {
            let sem = Arc::new(Semaphore::new(if is_sequential_bg { 1 } else { MAX_PARALLEL_DECOMPOSES }));
            let mut join_set: JoinSet<(String, usize)> = JoinSet::new();
            if let Some(ag) = ag_bg {
                for item in bg_reattach {
                    let (sem_c, st, ws, rid, ag_c, tid) = (Arc::clone(&sem), state_c.clone(), ws_id_c.clone(), run_id_c.clone(), ag.clone(), item.job.task_id.clone());
                    join_set.spawn(async move { let _p = sem_c.acquire_owned().await; (tid, reattach_and_finalize_decompose(&st, &ag_c, item, &ws, Some(&rid)).await) });
                }
            }
            for job in bg_retry {
                let (sem_c, st, ws, rid, ov) = (Arc::clone(&sem), state_c.clone(), ws_id_c.clone(), run_id_c.clone(), ov_c.clone());
                join_set.spawn(async move {
                    let _p = sem_c.acquire_owned().await;
                    let requested = job.payload_json.get("requested_count").and_then(Value::as_u64).map(|v| v as usize);
                    let hint = job.payload_json.get("hint").and_then(Value::as_str).map(ToString::to_string);
                    let job_mock = job.payload_json.get("use_mock").and_then(Value::as_bool).unwrap_or(use_mock);
                    let created = decompose_task_top_down_in_run(&st, &ws, Some(&rid), &job.task_id, requested, hint.as_deref(), job_mock, ov.as_ref(), None).await.map(|o| o.created_tasks.len()).unwrap_or(0);
                    (job.task_id, created)
                });
            }
            let mut total_created = finalized_created_total;
            while let Some(Ok((tid, created))) = join_set.join_next().await {
                still_decomposing.remove(&tid);
                total_created += created;
                if let Ok(latest) = state_c.store.get_run(&run_id_c).await && !is_active_run_status(latest.status) { join_set.abort_all(); break; }
                let _ = recompile_and_replan_run(&state_c, &run_id_c, &still_decomposing).await;
                if !is_sequential_bg {
                    dispatch_run_for_mode(&state_c, &run_id_c, mode, "recover_decompose_incremental").await;
                }
            }
            finish_decomposing_recovery(&state_c, &ws_id_c, &run_id_c, total_created).await;
            dispatch_run_for_mode(&state_c, &run_id_c, mode, "recover_decompose_done").await;
            state_c.active_runs.write().await.remove(&run_id_c);
        });
        state.active_runs.write().await.insert(run_id.to_string(), handle);
    } else if rt_state.decomposing || !decompose_jobs.is_empty() {
        let _ = recompile_and_replan_run(state, run_id, &HashSet::new()).await;
        finish_decomposing_recovery(state, &run.workspace_id, run_id, finalized_created_total).await;
    }

    // 2. Recover interrupted Step / SharedGroup jobs & stuck claimed/running steps.
    let mut step_job_by_task: HashMap<String, RuntimeJob> = step_jobs.into_iter().map(|j| (j.task_id.clone(), j)).collect();
    let mut interrupted_task_ids: BTreeSet<String> = step_job_by_task.keys().cloned().chain(force_aborted_tasks.iter().cloned()).collect();
    let step_status_by_task: HashMap<&str, TaskStatus> = run_steps.iter().map(|s| (s.task_id.as_str(), s.status)).collect();
    let deps_by_task: HashMap<&str, &[String]> = run.compiled_plan.tasks.iter().map(|p| (p.task_id.as_str(), p.depends_on_task_ids.as_slice())).collect();
    for step in &run_steps {
        let deps_ok = deps_by_task.get(step.task_id.as_str()).is_none_or(|deps| deps.iter().all(|d| step_status_by_task.get(d.as_str()).is_none_or(|st| *st == TaskStatus::Done)));
        if matches!(step.status, TaskStatus::Claimed | TaskStatus::Running) || (force && deps_ok && matches!(step.status, TaskStatus::Failed | TaskStatus::Cancelled)) {
            interrupted_task_ids.insert(step.task_id.clone());
        }
    }

    let latest_run = state.store.get_run(run_id).await.unwrap_or(run);
    for task_id in interrupted_task_ids {
        if state.in_flight_steps.lock().await.contains(&(run_id.to_string(), task_id.clone())) { continue; }
        let (job_opt, task_opt, step_opt) = (step_job_by_task.remove(&task_id), state.store.get_task(&task_id).await.ok(), run_steps.iter().find(|s| s.task_id == task_id));
        if let Some(ref task) = task_opt
            && !(matches!(task.status, TaskStatus::Claimed | TaskStatus::Running) || (force && matches!(task.status, TaskStatus::Failed | TaskStatus::Cancelled)))
        {
            if let Some(ref job) = job_opt { let _ = state.store.finish_runtime_job(&job.id, RuntimeJobStatus::Completed, None).await; }
            continue;
        }

        if !force && let Some(ref job) = job_opt && is_ag_conv_job(job)
            && let (Some(ag), Some(cid), Some(task)) = (ag_adapter.as_ref(), job.conversation_id.as_deref(), task_opt.as_ref())
            && let Ok(conv) = ag.get_conversation(cid).await
        {
            let (conv_state, summary, _) = extract_conversation_state_and_summary(&conv);
            let agent_id = job.agent_id.clone().or_else(|| step_opt.and_then(|s| s.agent_id.clone())).unwrap_or_else(|| format!("live-recovered-{}", short_id(&task_id)));
            if conv_state == "RUN_STATE_IDLE" {
                reconcile_and_finish_step_job(state, &latest_run, task, &agent_id, &summary, &job.id).await;
                report.reattached_steps += 1;
                continue;
            } else if conv_state == "RUN_STATE_RUNNING" && state.in_flight_steps.lock().await.insert((run_id.to_string(), task_id.clone())) {
                let (st, ag_c, job_c, task_c, run_c) = (state.clone(), ag.clone(), job.clone(), task.clone(), latest_run.clone());
                let (step_id_c, cid_c, rid_reg, tid_reg) = (step_opt.map(|s| s.id.clone()).unwrap_or_else(|| format!("step-{}", short_id(&task_id))), cid.to_string(), run_c.id.clone(), task_c.id.clone());
                let handle = tokio::spawn(async move {
                    match attach_and_drain_events(&ag_c, step_id_c, task_c.id.clone(), cid_c, job_c.model.clone()).await {
                        Ok(outcome) => reconcile_and_finish_step_job(&st, &run_c, &task_c, &agent_id, &outcome.summary, &job_c.id).await,
                        Err(err) => {
                            let _ = st.store.finish_runtime_job(&job_c.id, RuntimeJobStatus::Failed, Some(&err.to_string())).await;
                            handle_worker_step_error(&st, &run_c.workspace_id, &run_c.id, &task_c.id, &agent_id, &err).await;
                        }
                    }
                    st.finish_in_flight_steps(&[(run_c.id, task_c.id)]).await;
                });
                state.register_in_flight_step_handle(&rid_reg, &tid_reg, handle.abort_handle()).await;
                report.reattached_steps += 1;
                continue;
            }
        }

        if let Some(ref job) = job_opt {
            let _ = state.store.finish_runtime_job(&job.id, RuntimeJobStatus::Failed, Some(if force { "force aborted hung worker" } else { "interrupted by server restart" })).await;
        }
        let step_attempts = state.store.count_runtime_jobs_for_task(Some(run_id), &task_id, RuntimeJobKind::Step).await?
            + state.store.count_runtime_jobs_for_task(Some(run_id), &task_id, RuntimeJobKind::SharedGroup).await?;
        let agent_id = job_opt.as_ref().and_then(|j| j.agent_id.clone()).or_else(|| step_opt.and_then(|s| s.agent_id.clone())).unwrap_or_else(|| "system:recovery".into());
        if force || step_attempts < MAX_RECOVERY_ATTEMPTS {
            let reason = if force { "force recovered and re-dispatched" } else { "recovered after server restart" };
            if state.store.reset_step_to_ready_for_recovery(&latest_run.workspace_id, run_id, &task_id, reason, force).await? {
                let _ = state.lease_mgr.release_for_task(&task_id);
                report.reset_steps += 1;
            }
        } else {
            let _ = state.store.release_or_fail_task(&latest_run.workspace_id, Some(run_id), &task_id, &agent_id, true, "recovery attempt limit exceeded after server restart").await;
            let _ = state.lease_mgr.release_for_task(&task_id);
            report.reset_steps += 1;
        }
    }

    let _ = state.store.advance_run(run_id).await;
    state.reconcile_workspace_leases(&latest_run.workspace_id).await;
    let conflicts = state.store.list_worktree_merge_conflicts(&latest_run.workspace_id, Some(run_id)).await.unwrap_or_default();
    for rec in &conflicts {
        let gk = AppState::conflict_guard_key(&rec.run_id, &rec.incoming_task_id);
        if rec.status == WorktreeConflictStatus::Resolving && !state.in_flight_conflicts.lock().await.contains(&gk) {
            let _ = state.store.update_worktree_merge_conflict_status(&rec.id, WorktreeConflictStatus::Escalated, None, None, None, Some("conflict resolution interrupted by server restart; ready for retry")).await;
        }
    }

    // Retry stuck pending_worktree_merges belonging to already-Done tasks (e.g. after a previous merge error).
    let pending_merges = state.store.list_pending_worktree_merges_for_run(run_id).await.unwrap_or_default();
    let mut stuck_items: Vec<(PendingWorktreeMerge, Option<String>)> = Vec::new();
    if !pending_merges.is_empty() {
        let pending_apps = state.store.list_approvals(&latest_run.workspace_id, Some(ApprovalStatus::Pending)).await.unwrap_or_default();
        let latest_conflicts = state.store.list_worktree_merge_conflicts(&latest_run.workspace_id, Some(run_id)).await.unwrap_or_default();
        let step_agent_by_task: HashMap<String, Option<String>> = state.store.list_run_steps(run_id).await.unwrap_or_default().into_iter().map(|s| (s.task_id, s.agent_id)).collect();
        for rec in pending_merges {
            let Ok(task) = state.store.get_task(&rec.task_id).await else { continue; };
            if task.status != TaskStatus::Done { continue; }
            let gk = AppState::conflict_guard_key(run_id, &rec.task_id);
            if state.in_flight_conflicts.lock().await.contains(&gk) { continue; }
            let has_pending_completion = pending_apps.iter().any(|a| a.run_id.as_deref() == Some(run_id) && a.task_id.as_deref() == Some(rec.task_id.as_str()) && a.kind == ApprovalKind::TaskCompletion);
            if has_pending_completion { continue; }
            if !force {
                let has_pending_override = pending_apps.iter().any(|a| a.run_id.as_deref() == Some(run_id) && a.task_id.as_deref() == Some(rec.task_id.as_str()) && a.kind == ApprovalKind::FileConflictOverride);
                let has_active_conflict = latest_conflicts.iter().any(|c| c.incoming_task_id == rec.task_id && matches!(c.status, WorktreeConflictStatus::Resolving | WorktreeConflictStatus::Escalated));
                if has_pending_override || has_active_conflict { continue; }
            }
            let repo_path = Path::new(&rec.repo_root);
            if !repo_path.exists() || !repo_path.join(".git").exists() { continue; }
            let agent_hint = step_agent_by_task.get(&rec.task_id).and_then(|v| v.clone()).or(task.assigned_agent_id);
            stuck_items.push((record_to_pending_merge(rec), agent_hint));
        }
    }
    stuck_items.reverse();
    if !stuck_items.is_empty() {
        report.retried_pending_merges += stuck_items.len();
        let (st_c, ws_c, rid_c, force_c) = (state.clone(), latest_run.workspace_id.clone(), run_id.to_string(), force);
        tokio::spawn(async move {
            for (item, agent_hint) in stuck_items {
                match finalize_pending_merge_checked(&st_c, &ws_c, &item, agent_hint.as_deref(), None, None, Some("recovered pending worktree merge failed")).await {
                    Ok(MergeFinalization::Merged { .. }) => {
                        if force_c {
                            for app in st_c.store.list_approvals(&ws_c, Some(ApprovalStatus::Pending)).await.unwrap_or_default() {
                                if app.run_id.as_deref() == Some(rid_c.as_str()) && app.task_id.as_deref() == Some(item.task_id.as_str()) && app.kind == ApprovalKind::FileConflictOverride {
                                    let _ = st_c.mark_approval_handled(&app.id).await;
                                    let _ = st_c.store.resolve_approval_with_options(&app.id, true, "system:recovery", Some("Auto-resolved after recovered worktree merge succeeded"), false).await;
                                }
                            }
                        }
                        advance_and_dispatch_run(&st_c, &ws_c, &rid_c).await;
                    }
                    Ok(MergeFinalization::Escalated { .. }) | Err(_) => {}
                }
            }
        });
    }

    if report.has_activity() {
        report.recovered_runs = 1;
        if !force { let _ = state.store.increment_run_recovery_attempts(run_id, None).await; }
        let _ = state.store.append_audit_event(&latest_run.workspace_id, Some(run_id), None, None, "run.recovered", "system:recovery", serde_json::to_value(&report).unwrap_or_else(|_| json!({}))).await;
    }

    if !spawned_bg_decompose && let Ok(refreshed) = state.store.get_run(run_id).await {
        if refreshed.status == lokiro_core::RunStatus::Running {
            let mode = if rt_state.dispatch_mode == RunDispatchMode::None { resolve_dispatch_mode_for_resume(state, run_id).await } else { rt_state.dispatch_mode };
            if mode != RunDispatchMode::None { mark_ready_steps_deferred_if_in_flight(state, run_id).await; }
            dispatch_run_for_mode(state, run_id, mode, if force { "recover_run_force" } else { "recover_run" }).await;
        }
        if is_active_run_status(refreshed.status) { maybe_spawn_turbo_sweep(state, &refreshed.workspace_id, run_id, false).await; }
    }
    Ok(report)
}

/// Recovers all interrupted runs and standalone decompose jobs at orchestrator startup.
pub async fn recover_orchestrator_state(state: &AppState) -> LokiroResult<RecoveryReport> {
    if state.in_flight_conflicts.lock().await.is_empty() && let Ok(workspaces) = state.store.list_workspaces().await {
        let mut seen_roots = HashSet::new();
        for ws in workspaces {
            let resolved = crate::workspace_path::resolve_local_workspace_root_path(&ws.root_path);
            let root = if resolved.is_empty() { PathBuf::from(&ws.root_path) } else { PathBuf::from(resolved) };
            let key = root.to_string_lossy().replace('\\', "/").to_lowercase();
            if !key.is_empty() && seen_roots.insert(key) && root.join(".git").exists() {
                state.worktree_mgr.cleanup_orphaned_merge_worktrees(&root).await;
            }
        }
    }
    let mut aggregate = RecoveryReport::default();
    for run in state.store.list_active_runs_all_workspaces().await? {
        match recover_run(state, &run.id).await { Ok(rep) => aggregate.merge(rep), Err(err) => tracing::warn!(run_id = %run.id, error = %err, "startup run recovery failed") }
    }
    let standalone: Vec<RuntimeJob> = state.store.list_active_runtime_jobs(None).await?.into_iter().filter(|j| j.run_id.is_none() && j.job_kind == RuntimeJobKind::Decompose).collect();
    if !standalone.is_empty() {
        let ag_adapter = resolve_antigravity_adapter_for_recovery(state).await;
        for job in standalone {
            let ws_id = job.workspace_id.clone();
            match recover_decomposing_job_sync_or_queue(state, &job, &ws_id, None, ag_adapter.as_ref()).await {
                Ok(DecomposeRecoveryOutcome::Reattach(item)) => {
                    if let Some(ag) = ag_adapter.clone() {
                        aggregate.reattached_decomposes += 1;
                        let st = state.clone();
                        tokio::spawn(async move { let _ = reattach_and_finalize_decompose(&st, &ag, *item, &ws_id, None).await; });
                    } else { let _ = state.store.finish_runtime_job(&item.job.id, RuntimeJobStatus::Failed, Some("interrupted by server restart")).await; }
                }
                Ok(DecomposeRecoveryOutcome::Retry(j)) => { let _ = state.store.finish_runtime_job(&j.id, RuntimeJobStatus::Failed, Some("interrupted by server restart")).await; aggregate.failed_decomposes += 1; }
                Ok(DecomposeRecoveryOutcome::Finalized(_)) => aggregate.finalized_decomposes += 1,
                Ok(DecomposeRecoveryOutcome::Failed) => aggregate.failed_decomposes += 1,
                Err(_) => { let _ = state.store.finish_runtime_job(&job.id, RuntimeJobStatus::Failed, Some("interrupted by server restart")).await; }
            }
        }
    }
    Ok(aggregate)
}

pub(super) async fn run_watchdog_tick(state: &AppState) {
    let mut stalled_runs = BTreeSet::new();
    for (rid, tid, idle) in state.list_stalled_in_flight_steps(step_stall_timeout()).await {
        if state.abort_in_flight_step(&rid, &tid).await {
            let reason = format!("step stalled with no activity for {}s", idle.as_secs());
            if let Ok(Some(rec)) = state.store.get_pending_worktree_merge(&rid, &tid).await {
                let item = record_to_pending_merge(rec);
                let title = state.store.get_task(&tid).await.map(|t| t.title).unwrap_or_else(|_| tid.clone());
                let _ = checkpoint_or_cleanup_worktree(state, &item, &title, "watchdog_stalled").await;
            }
            if let Ok(run) = state.store.get_run(&rid).await {
                let _ = state.store.append_audit_event(&run.workspace_id, Some(&rid), Some(&tid), None, "run.step_stalled", "system:watchdog", json!({ "idle_secs": idle.as_secs(), "reason": &reason })).await;
            }
            for job in state.store.list_active_runtime_jobs(Some(&rid)).await.unwrap_or_default().into_iter().filter(|j| j.task_id == tid) {
                let _ = state.store.finish_runtime_job(&job.id, RuntimeJobStatus::Failed, Some(&reason)).await;
            }
            stalled_runs.insert(rid);
        }
    }
    for rid in stalled_runs { if let Err(err) = recover_run(state, &rid).await { tracing::debug!(run_id = %rid, error = %err, "watchdog stall recovery failed"); } }

    let Ok(active_runs) = state.store.list_active_runs_all_workspaces().await else { return; };
    state.active_runs.write().await.retain(|_, h| !h.is_finished());

    for run in active_runs {
        if state.active_runs.read().await.contains_key(&run.id) { continue; }
        let (rt, active_jobs, steps) = (
            state.store.get_run_runtime_state(&run.id).await.ok().flatten(),
            state.store.list_active_runtime_jobs(Some(&run.id)).await.unwrap_or_default(),
            state.store.list_run_steps(&run.id).await.unwrap_or_default(),
        );
        let has_stuck_step = {
            let inf = state.in_flight_steps.lock().await;
            run.status == lokiro_core::RunStatus::Running && steps.iter().any(|s| matches!(s.status, TaskStatus::Claimed | TaskStatus::Running) && !inf.contains(&(run.id.clone(), s.task_id.clone())))
        };
        let is_stuck_decomposing = rt.as_ref().is_some_and(|s| s.decomposing);
        let is_empty_zombie = run.status == lokiro_core::RunStatus::Running && steps.is_empty() && !is_stuck_decomposing && active_jobs.is_empty();
        if rt.is_none() || is_stuck_decomposing || !active_jobs.is_empty() || has_stuck_step || is_empty_zombie {
            if let Err(err) = recover_run(state, &run.id).await { tracing::debug!(run_id = %run.id, error = %err, "watchdog run recovery skipped/failed"); }
            continue;
        }
        if is_active_run_status(run.status) {
            let all_terminal = !steps.is_empty() && steps.iter().all(|s| matches!(s.status, TaskStatus::Done | TaskStatus::Cancelled));
            let has_ready = run.status == lokiro_core::RunStatus::Running && steps.iter().any(|s| s.status == TaskStatus::Ready);
            let has_unlockable = steps.iter().any(|s| {
                s.status == TaskStatus::Blocked && s.started_at.is_none()
                    && run.compiled_plan.tasks.iter().find(|p| p.task_id == s.task_id).is_none_or(|p| {
                        p.depends_on_task_ids.iter().all(|dep| steps.iter().find(|ds| ds.task_id == *dep).is_none_or(|ds| matches!(ds.status, TaskStatus::Done | TaskStatus::Cancelled)))
                    })
            });
            if all_terminal || has_ready || has_unlockable {
                let any_in_flight = { let inf = state.in_flight_steps.lock().await; steps.iter().any(|s| inf.contains(&(run.id.clone(), s.task_id.clone()))) };
                if !any_in_flight
                    && !run_has_merge_or_conflict_blockers(state, &run.workspace_id, &run.id).await
                    && !run_has_pending_dialogue_escalation(state, &run.workspace_id, &run.id).await
                {
                    let has_pending_app = state.store.list_approvals(&run.workspace_id, Some(ApprovalStatus::Pending)).await.unwrap_or_default().iter()
                        .any(|a| a.run_id.as_deref() == Some(run.id.as_str()) && matches!(a.kind, ApprovalKind::TaskCompletion | ApprovalKind::FileConflictOverride));
                    if has_ready || !has_pending_app { advance_and_dispatch_run(state, &run.workspace_id, &run.id).await; }
                }
            }
            maybe_spawn_turbo_sweep(state, &run.workspace_id, &run.id, true).await;
        }
    }
}

pub(super) async fn handle_step_execution_error(state: &AppState, workspace_id: &str, run_id: &str, task_id: &str, fallback_agent_id: &str, err: &LokiroError, label: &str) {
    if matches!(err, LokiroError::LeaseDenied(_) | LokiroError::Conflict(_)) {
        tracing::debug!(%run_id, %task_id, error = %err, "{label} step deferred by transient lease/claim contention");
    } else {
        tracing::warn!(%run_id, %task_id, error = %err, "{label} step execution failed");
    }
    handle_worker_step_error(state, workspace_id, run_id, task_id, fallback_agent_id, err).await;
}

async fn release_and_reconcile_task(state: &AppState, workspace_id: &str, run_id: &str, task_id: &str, agent_id: &str, failed: bool, reason: &str) {
    let _ = state.store.release_or_fail_task(workspace_id, Some(run_id), task_id, agent_id, failed, reason).await;
    let _ = state.lease_mgr.release_for_task(task_id);
    state.reconcile_workspace_leases(workspace_id).await;
}

pub(super) async fn handle_worker_step_error(state: &AppState, workspace_id: &str, run_id: &str, task_id: &str, fallback_agent_id: &str, err: &LokiroError) {
    let (run, task) = (state.store.get_run(run_id).await.ok(), state.store.get_task(task_id).await.ok());
    let step_agent_id = state.store.list_run_steps(run_id).await.ok().and_then(|s| s.into_iter().find(|x| x.task_id == task_id)).and_then(|s| s.agent_id);
    if run.as_ref().is_some_and(|r| is_terminal_run_status(r.status)) || task.as_ref().is_some_and(|t| matches!(t.status, TaskStatus::Done | TaskStatus::InReview | TaskStatus::Cancelled | TaskStatus::Failed)) { return; }
    if let Some(owner) = task.as_ref().and_then(|t| t.assigned_agent_id.as_deref()) && owner != fallback_agent_id && step_agent_id.as_deref() != Some(owner) { return; }

    let agent_id = task.as_ref().and_then(|t| t.assigned_agent_id.clone()).or(step_agent_id).unwrap_or_else(|| fallback_agent_id.to_string());
    if run.as_ref().is_some_and(|r| r.status == lokiro_core::RunStatus::Paused) {
        if task.as_ref().is_some_and(|t| matches!(t.status, TaskStatus::Claimed | TaskStatus::Running) && t.assigned_agent_id.as_deref() == Some(agent_id.as_str())) {
            release_and_reconcile_task(state, workspace_id, run_id, task_id, &agent_id, false, "workflow run paused").await;
        }
        return;
    }
    if matches!(err, LokiroError::Conflict(_) | LokiroError::LeaseDenied(_)) { return; }
    release_and_reconcile_task(state, workspace_id, run_id, task_id, &agent_id, true, &err.to_string()).await;
}

fn in_flight_approval_merges() -> &'static tokio::sync::Mutex<HashMap<(String, String), usize>> {
    static MAP: OnceLock<tokio::sync::Mutex<HashMap<(String, String), usize>>> = OnceLock::new();
    MAP.get_or_init(|| tokio::sync::Mutex::new(HashMap::new()))
}

pub(crate) async fn mark_approval_merge_pending(run_id: &str, task_id: &str) {
    *in_flight_approval_merges().lock().await.entry((run_id.to_string(), task_id.to_string())).or_insert(0) += 1;
}

pub(crate) async fn clear_approval_merge_pending(run_id: &str, task_id: &str) {
    let mut guard = in_flight_approval_merges().lock().await;
    let key = (run_id.to_string(), task_id.to_string());
    if let Some(c) = guard.get_mut(&key) { if *c <= 1 { guard.remove(&key); } else { *c -= 1; } }
}

pub(super) fn is_merge_already_in_flight_err(err: &LokiroError) -> bool { matches!(err, LokiroError::Conflict(msg) if msg.contains("already in flight")) }

async fn load_run_task_ids<'a>(store: &lokiro_store::Store, run_id: &str, cached: &'a mut Option<HashSet<String>>) -> &'a HashSet<String> {
    if cached.is_none() {
        *cached = Some(store.list_run_steps(run_id).await.unwrap_or_default().into_iter().map(|s| s.task_id).collect());
    }
    cached.as_ref().expect("populated above")
}

async fn run_has_in_flight_merges_with_steps(state: &AppState, run_id: &str, cached: &mut Option<HashSet<String>>) -> bool {
    let has_app = in_flight_approval_merges().lock().await.keys().any(|(rid, _)| rid == run_id);
    let prefix = format!("{run_id}:");
    let has_conf = state.in_flight_conflicts.lock().await.iter().any(|k| k.starts_with(&prefix));
    if !has_app && !has_conf { return false; }
    let run_task_ids = load_run_task_ids(&state.store, run_id, cached).await;
    if has_app && { let p = in_flight_approval_merges().lock().await; run_task_ids.iter().any(|tid| p.contains_key(&(run_id.to_string(), tid.clone()))) } { return true; }
    if has_conf && { let c = state.in_flight_conflicts.lock().await; run_task_ids.iter().any(|tid| c.contains(&AppState::conflict_guard_key(run_id, tid))) } { return true; }
    false
}

pub(super) async fn run_has_in_flight_merges(state: &AppState, run_id: &str) -> bool {
    run_has_in_flight_merges_with_steps(state, run_id, &mut None).await
}

pub(super) async fn run_has_merge_or_conflict_blockers(state: &AppState, workspace_id: &str, run_id: &str) -> bool {
    let mut cached = None;
    if run_has_in_flight_merges_with_steps(state, run_id, &mut cached).await { return true; }
    if let Ok(conflicts) = state.store.list_worktree_merge_conflicts(workspace_id, Some(run_id)).await {
        let active: Vec<_> = conflicts.iter().filter(|c| matches!(c.status, WorktreeConflictStatus::Resolving | WorktreeConflictStatus::Escalated)).collect();
        if !active.is_empty() {
            let run_task_ids = load_run_task_ids(&state.store, run_id, &mut cached).await;
            if active.iter().any(|c| run_task_ids.contains(c.incoming_task_id.as_str())) { return true; }
        }
    }
    state.store.list_approvals(workspace_id, Some(ApprovalStatus::Pending)).await.is_ok_and(|apps| {
        apps.iter().any(|a| a.run_id.as_deref() == Some(run_id) && a.kind == ApprovalKind::FileConflictOverride)
    })
}

pub(super) async fn advance_run_for_in_review_task(state: &AppState, workspace_id: &str, run_id: &str, task_id: &str) {
    if let Ok(latest) = state.store.get_task(task_id).await
        && latest.status == TaskStatus::InReview
        && !run_has_merge_or_conflict_blockers(state, workspace_id, run_id).await
        && !run_has_pending_dialogue_escalation(state, workspace_id, run_id).await
    {
        let _ = state.store.advance_run(run_id).await;
    }
}

pub(super) async fn dispatch_run_for_mode(state: &AppState, run_id: &str, mode: RunDispatchMode, context: &str) {
    let res = match mode { RunDispatchMode::Mock => dispatch_mock_run(state, run_id).await, RunDispatchMode::Live => dispatch_live_run(state, run_id).await, RunDispatchMode::None => Ok(()) };
    if let Err(err) = res { tracing::warn!(%run_id, ?mode, context, error = %err, "dispatch run failed"); }
}

/// Per-`run_id` single-flight / coalesced advance-and-dispatch executor.
pub(super) async fn coalesced_advance_and_dispatch(state: &AppState, run_id: &str, mut advance: bool, mut workspace_id: Option<String>, context: &str) {
    let Some(mut guard) = state.try_begin_coalesced_dispatch(run_id, advance, workspace_id.as_deref(), context) else { return; };
    let mut cur_context = context.to_string();
    loop {
        { let lifecycle = state.run_lifecycle_lock(run_id).await; let _g = lifecycle.lock().await; }
        if advance {
            let has_in_flight_merges = run_has_in_flight_merges(state, run_id).await;
            let resolved_ws_id = match workspace_id.as_deref() {
                Some(ws) => Some(ws.to_string()),
                None => state.store.get_run(run_id).await.ok().map(|r| r.workspace_id),
            };
            let has_dialogue_escalation = match resolved_ws_id.as_deref() {
                Some(ws) => run_has_pending_dialogue_escalation(state, ws, run_id).await,
                None => false,
            };
            if !is_run_decomposing(&state.store, run_id).await && !has_dialogue_escalation {
                if !has_in_flight_merges && let Err(err) = state.store.advance_run(run_id).await {
                    tracing::debug!(%run_id, context = %cur_context, error = %err, "coalesced advance_run failed");
                }
                if let Some(ref ws_id) = workspace_id { state.reconcile_workspace_leases(ws_id).await; }
                // Even while one branch has an in-flight merge, immediately dispatch independent Ready branches.
                let mode = run_dispatch_mode(&state.store, run_id).await;
                dispatch_run_for_mode(state, run_id, mode, &cur_context).await;
            }
        } else {
            let mode = run_dispatch_mode(&state.store, run_id).await;
            dispatch_run_for_mode(state, run_id, mode, &cur_context).await;
        }
        match guard.finish_or_take_next() {
            Some((next_adv, next_ws, next_ctx)) => { advance = next_adv; workspace_id = next_ws; cur_context = next_ctx; }
            None => break,
        }
    }
}

pub(super) async fn mark_ready_steps_deferred_if_in_flight(state: &AppState, run_id: &str) {
    if !state.in_flight_steps.lock().await.iter().any(|(rid, _)| rid == run_id) { return; }
    if state.store.get_run(run_id).await.ok().is_none_or(|r| r.status != lokiro_core::RunStatus::Running) { return; }
    for step in state.store.list_run_steps(run_id).await.unwrap_or_default() {
        if step.status == TaskStatus::Ready { let _ = state.mark_step_deferred_if_in_flight(run_id, &step.task_id).await; }
    }
}

pub(super) fn advance_and_dispatch_run<'a>(state: &'a AppState, workspace_id: &'a str, run_id: &'a str) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
    Box::pin(async move { coalesced_advance_and_dispatch(state, run_id, true, Some(workspace_id.to_string()), "after merge/cleanup").await; })
}

pub(super) async fn handle_audit_event(state: &AppState, ev: AuditEvent) {
    match ev.event_type.as_str() {
        "task.handoff" | "run.step_completed" => {
            let Some(ref rid) = ev.run_id else { return; };
            let is_decomposing = is_run_decomposing(&state.store, rid).await;
            if ev.payload.get("task_status").and_then(Value::as_str) == Some("in_review") {
                if !is_decomposing && let Some(ref tid) = ev.task_id { advance_run_for_in_review_task(state, &ev.workspace_id, rid, tid).await; }
                coalesced_advance_and_dispatch(state, rid, false, None, "task.handoff_in_review").await;
                return;
            }
            if let Some(ref tid) = ev.task_id && state.in_flight_steps.lock().await.contains(&(rid.clone(), tid.clone())) { return; }
            let should_advance = !is_decomposing && !run_has_in_flight_merges(state, rid).await;
            coalesced_advance_and_dispatch(state, rid, should_advance, None, &ev.event_type).await;
        }
        "task.updated" if ev.payload.get("status").and_then(Value::as_str) == Some("ready") => {
            if let Some(ref rid) = ev.run_id && run_dispatch_mode(&state.store, rid).await != RunDispatchMode::None {
                if let Some(ref tid) = ev.task_id { let _ = state.mark_step_deferred_if_in_flight(rid, tid).await; }
                coalesced_advance_and_dispatch(state, rid, false, None, "task.updated").await;
            }
        }
        "run.resumed" => {
            if let Some(ref rid) = ev.run_id && resolve_dispatch_mode_for_resume(state, rid).await != RunDispatchMode::None {
                if let Some(ref tid) = ev.task_id { let _ = state.mark_step_deferred_if_in_flight(rid, tid).await; } else { mark_ready_steps_deferred_if_in_flight(state, rid).await; }
                coalesced_advance_and_dispatch(state, rid, false, None, &ev.event_type).await;
            }
        }
        "run.started" | "run.mode_changed" => {
            if let Some(ref rid) = ev.run_id && let Some(mode) = ev.payload.get("run_mode").and_then(Value::as_str) {
                let is_turbo = mode.eq_ignore_ascii_case("turbo");
                state.set_run_turbo_mode(rid, is_turbo).await;
                if is_turbo { let (st, r) = (state.clone(), rid.clone()); tokio::spawn(async move { sweep_turbo_pending_approvals_for_run(&st, &r).await; }); }
            }
        }
        "run.execution_mode_changed" => {
            if let Some(ref rid) = ev.run_id
                && let Some(mode_str) = ev.payload.get("execution_mode").and_then(Value::as_str)
                && let Ok(mode) = mode_str.parse::<ExecutionMode>()
            {
                state.set_run_execution_mode(rid, mode).await;
                if !mode.is_sequential_single_window() {
                    coalesced_advance_and_dispatch(state, rid, false, Some(ev.workspace_id.clone()), "run.execution_mode_changed").await;
                }
            }
        }
        "approval.requested" => {
            if let Some(ref rid) = ev.run_id && let Some(aid) = ev.payload.get("approval_id").and_then(Value::as_str) && is_run_turbo_mode(state, &ev.workspace_id, rid).await {
                let (st, aid) = (state.clone(), aid.to_string());
                tokio::spawn(async move { review_and_settle_approval_turbo(&st, &aid).await; });
            }
        }
        "approval.resolved" => {
            if let Some(aid) = ev.payload.get("approval_id").and_then(Value::as_str) && ev.payload.get("action").and_then(Value::as_str) != Some("continue_with_supplement") {
                let (approved, st, aid) = (ev.payload.get("status").and_then(Value::as_str) == Some("approved"), state.clone(), aid.to_string());
                tokio::spawn(async move { handle_approval_resolved(&st, &aid, approved, false, false).await; });
            }
        }
        "context.patch_resolved" => {
            if ev.payload.get("approved").and_then(Value::as_bool).unwrap_or(false) && let Some(pid) = ev.payload.get("proposal_id").and_then(Value::as_str) { auto_apply_approved_proposal(state, pid).await; }
        }
        "run.completed" => { if let Some(ref rid) = ev.run_id { cleanup_run_orchestrator_state(state, rid, false).await; } }
        "run.failed" | "run.cancelled" => { if let Some(ref rid) = ev.run_id { cleanup_run_orchestrator_state(state, rid, true).await; } }
        _ => {}
    }
}

pub(super) async fn handle_approval_resolved(state: &AppState, approval_id: &str, approved: bool, continue_with_supplement: bool, auto_redispatch: bool) {
    if !continue_with_supplement && !state.mark_approval_handled(approval_id).await { return; }
    state.relay_runtime_approval(approval_id, approved).await;
    let Ok(approval) = state.store.get_approval(approval_id).await else { return; };

    if approved && approval.kind == ApprovalKind::ContextPatch && let Some(pid) = approval.payload.get("proposal_id").and_then(Value::as_str) {
        auto_apply_approved_proposal(state, pid).await;
    }

    if approval.kind == ApprovalKind::TaskCompletion && let (Some(rid), Some(tid)) = (&approval.run_id, &approval.task_id) {
        if continue_with_supplement {
            if is_dialogue_escalation_approval(&approval) {
                reset_task_clarification_rounds(state, &approval.workspace_id, rid, tid).await;
            }
            let _ = state.store.advance_run(rid).await;
            let mut mode = run_dispatch_mode(&state.store, rid).await;
            if mode == RunDispatchMode::None && auto_redispatch {
                let _ = ensure_run_runtime_state(&state.store, rid, &approval.workspace_id, RunDispatchMode::Live).await;
                mode = RunDispatchMode::Live;
            }
            if mode != RunDispatchMode::None {
                let _ = state.mark_step_deferred_if_in_flight(rid, tid).await;
                coalesced_advance_and_dispatch(state, rid, false, None, "approval.supplement").await;
            }
            return;
        }
        if let Some(merge_item) = peek_pending_worktree_merge_item(&state.store, rid, tid).await {
            if approved {
                let task_title = state.store.get_task(tid).await.map(|t| t.title).unwrap_or_else(|_| tid.to_string());
                let wt_exists = merge_item.worktree.worktree_path.exists();
                let has_commits = if wt_exists {
                    commit_worktree_and_check_ahead(state, &merge_item.worktree, &merge_item.target_branch, tid, &task_title).await.1
                } else { state.worktree_mgr.has_commits_ahead(&merge_item.worktree.repo_root, &merge_item.worktree.branch, &merge_item.target_branch).await };
                if wt_exists && !has_commits {
                    let _ = cleanup_worktree_only(state, &merge_item).await;
                } else {
                    match finalize_pending_merge_checked(state, &approval.workspace_id, &merge_item, approval.agent_id.as_deref(), Some(&approval), None, Some("deferred worktree merge failed")).await {
                        Ok(MergeFinalization::Merged { .. }) => {}
                        Ok(MergeFinalization::Escalated { .. }) | Err(_) => { clear_approval_merge_pending(rid, tid).await; return; }
                    }
                }
            } else { let _ = cleanup_worktree_only(state, &merge_item).await; }
        }
        if approved { clear_approval_merge_pending(rid, tid).await; }

        if !run_has_in_flight_merges(state, rid).await {
            if approved { coalesced_advance_and_dispatch(state, rid, true, Some(approval.workspace_id.clone()), "approval.approved").await; }
            else { let _ = state.store.advance_run(rid).await; state.reconcile_workspace_leases(&approval.workspace_id).await; }
        } else {
            state.reconcile_workspace_leases(&approval.workspace_id).await;
            coalesced_advance_and_dispatch(state, rid, false, Some(approval.workspace_id.clone()), "approval.resolved_while_merging").await;
        }
    } else if approval.kind == ApprovalKind::FileConflictOverride && let Some(conflict_id) = approval.payload.get("conflict_id").and_then(Value::as_str) {
        if approved || continue_with_supplement {
            if let Err(err) = retry_conflict_resolution(state, conflict_id, approval.decision_note.as_deref()).await {
                tracing::warn!(%conflict_id, error = %err, "retry_conflict_resolution on FileConflictOverride failed");
                if let Ok(rec) = state.store.get_worktree_merge_conflict(conflict_id).await {
                    let item = PendingWorktreeMerge { worktree: WorktreeInfo { repo_root: PathBuf::new(), worktree_path: PathBuf::from(&rec.worktree_path), branch: rec.branch, base_ref: rec.target_branch.clone() }, target_branch: rec.target_branch, run_id: rec.run_id, task_id: rec.incoming_task_id };
                    emit_worktree_merge_failed(state, &rec.workspace_id, &item, rec.incoming_agent_id.as_deref(), &err.to_string()).await;
                }
            }
        } else {
            let _ = state.store.update_worktree_merge_conflict_status(conflict_id, WorktreeConflictStatus::Failed, None, None, None, Some("Rejected by human director")).await;
            if let (Some(rid), Some(tid)) = (&approval.run_id, &approval.task_id) && let Some(item) = take_pending_worktree_merge_item(&state.store, rid, tid).await {
                let _ = cleanup_worktree_only(state, &item).await;
            }
        }
    }
}

async fn auto_apply_approved_proposal(state: &AppState, proposal_id: &str) {
    let Ok(p) = state.store.get_context_proposal(proposal_id).await else { return; };
    if p.status != PatchStatus::Approved { return; }
    let reviewer = p.reviewed_by.as_deref().unwrap_or("orchestrator");
    if let Err(err) = state.store.apply_context_revision(&p.doc_id, p.base_version, &p.proposed_content, &p.diff_summary, reviewer, Some(&p.id)).await {
        tracing::warn!(%proposal_id, error = %err, "failed to auto-apply approved context patch");
    }
}
