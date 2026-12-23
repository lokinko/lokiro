use super::*;

pub(super) async fn resolve_antigravity_adapter_for_recovery(state: &AppState) -> Option<AntigravityConversationAdapter> {
    if let Some(ov) = state.antigravity_conversation_override.read().await.as_ref()
    { return Some(ov.clone()); }
    AntigravityConversationAdapter::from_env()
}

pub(super) async fn attach_and_drain_events(ag: &AntigravityConversationAdapter, step_id: String, task_id: String, cid: String, model: Option<String>) -> LokiroResult<lokiro_runtime::ExecutionOutcome> {
    let (events_tx, mut events_rx) = mpsc::channel(32);
    let relay = tokio::spawn(async move { while events_rx.recv().await.is_some() {} });
    let res = ag.attach_and_wait(step_id, task_id, cid, model, events_tx).await;
    let _ = relay.await;
    res
}

pub(super) fn parse_provider_str(s: &str) -> Option<AgentProvider> { serde_json::from_value(Value::String(s.to_string())).ok() }

pub(super) fn parse_transport_str(s: &str) -> Option<AgentTransport> { serde_json::from_value(Value::String(s.to_string())).ok() }

pub(super) fn extract_conversation_state_and_summary(payload: &Value) -> (&str, String, Option<String>) {
    let conv = payload.get("conversation").unwrap_or(payload);
    let conv_state = conv.get("state");
    let run_state = conv_state.and_then(|s| s.get("runState")).and_then(Value::as_str).unwrap_or("RUN_STATE_IDLE");
    let summary = conv_state.and_then(|s| s.get("summary")).and_then(Value::as_str).map(str::trim).unwrap_or("").to_string();
    let resolved_model = AntigravityConversationAdapter::extract_conversation_model(payload);
    (run_state, summary, resolved_model)
}

pub(super) async fn reconstruct_legacy_run_state_if_needed(state: &AppState, run: &lokiro_core::WorkflowRun) -> LokiroResult<RunRuntimeState> {
    if let Some(existing) = state.store.get_run_runtime_state(&run.id).await? { return Ok(existing); }

    let events = state.store.list_timeline(&run.workspace_id, Some(&run.id), None, None, Some(500)).await?;
    let mut dispatch_mode = RunDispatchMode::None;
    let mut decomposing = false;

    #[derive(Default)]
    struct LegacyDecomposeTrack { provider: Option<AgentProvider>, transport: Option<AgentTransport>, agent_id: Option<String>, conversation_id: Option<String>, model: Option<String> }

    type StepConversationEntry = (Option<AgentProvider>, Option<AgentTransport>, String, Option<String>);
    let mut open_decomposes: HashMap<String, LegacyDecomposeTrack> = HashMap::new();
    let mut step_conversations: HashMap<String, StepConversationEntry> = HashMap::new();

    for ev in &events {
        match ev.event_type.as_str() {
            "orchestrator.mock_dispatched" => { dispatch_mode = RunDispatchMode::Mock; }
            "orchestrator.step_dispatched" => { dispatch_mode = RunDispatchMode::Live; }
            "run.decomposing_started" => {
                decomposing = true;
                match ev.payload.get("mode").and_then(Value::as_str) {
                    Some("mock") => dispatch_mode = RunDispatchMode::Mock, Some("live") => dispatch_mode = RunDispatchMode::Live,
                    _ if dispatch_mode == RunDispatchMode::None => { dispatch_mode = RunDispatchMode::Live; }
                    _ => {}
                }
            }
            "run.decomposing_completed" | "run.cancelled" | "run.failed" | "run.completed" => { decomposing = false; }
            "task.decompose_dispatched" => {
                let provider = ev.payload.get("provider").and_then(Value::as_str).and_then(parse_provider_str);
                let transport = ev.payload.get("transport").and_then(Value::as_str).and_then(parse_transport_str);
                let model = ev.payload.get("effective_model").or_else(|| ev.payload.get("requested_model")).and_then(Value::as_str).map(ToString::to_string);
                if provider == Some(AgentProvider::Mock) { dispatch_mode = RunDispatchMode::Mock; } else if dispatch_mode == RunDispatchMode::None { dispatch_mode = RunDispatchMode::Live; }
                if let Some(tid) = ev.task_id.as_ref() {
                    open_decomposes.insert(tid.clone(), LegacyDecomposeTrack { provider, transport, agent_id: ev.agent_id.clone(), conversation_id: None, model });
                }
            }
            "task.conversation_state" => {
                let Some(tid) = ev.task_id.as_ref() else { continue; };
                let Some(cid) = ev.payload.get("conversation_id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string)
                else { continue; };
                let phase = ev.payload.get("phase").and_then(Value::as_str);
                let provider = ev.payload.get("provider").and_then(Value::as_str).and_then(parse_provider_str);
                let transport = ev.payload.get("transport").and_then(Value::as_str).and_then(parse_transport_str);
                let model = ev.payload.get("resolved_model").or_else(|| ev.payload.get("effective_model")).and_then(Value::as_str).map(ToString::to_string);
                if phase == Some("decomposing") || open_decomposes.contains_key(tid) {
                    let entry = open_decomposes.entry(tid.clone()).or_default();
                    entry.conversation_id = Some(cid);
                    if entry.provider.is_none() { entry.provider = provider; }
                    if entry.transport.is_none() { entry.transport = transport; }
                    if entry.model.is_none() { entry.model = model; }
                    if entry.agent_id.is_none() { entry.agent_id = ev.agent_id.clone(); }
                } else { step_conversations.insert(tid.clone(), (provider, transport, cid, model)); }
            }
            "task.decompose_completed" | "task.decompose_failed" => { if let Some(tid) = ev.task_id.as_ref() { open_decomposes.remove(tid); } }
            _ => {}
        }
    }

    let persisted = state.store.upsert_run_runtime_state(RunRuntimeState {
            run_id: run.id.clone(), workspace_id: run.workspace_id.clone(), dispatch_mode, decomposing, override_provider: None, override_model: None, override_effort: None, recovery_attempts: 0, last_error: None, updated_at: Utc::now(),
        }).await?;

    if decomposing {
        for (tid, track) in open_decomposes {
            if !state.store.has_active_runtime_job_for_task(&tid, RuntimeJobKind::Decompose).await?
            {
                let _ = state.store.create_runtime_job(RuntimeJob {
                        id: String::new(), workspace_id: run.workspace_id.clone(), run_id: Some(run.id.clone()), task_id: tid, job_kind: RuntimeJobKind::Decompose,
                        status: RuntimeJobStatus::Running, provider: track.provider, transport: track.transport, agent_id: track.agent_id, conversation_id: track.conversation_id, model: track.model, effort: None, attempt_count: 1, last_error: None,
                        payload_json: json!({ "legacy_reconstructed": true }), started_at: Utc::now(), updated_at: Utc::now(), finished_at: None,
                    }).await;
            }
        }
    }

    let steps = state.store.list_run_steps(&run.id).await?;
    for step in steps {
        if matches!(step.status, TaskStatus::Claimed | TaskStatus::Running) && !state.store.has_active_runtime_job_for_task(&step.task_id, RuntimeJobKind::Step).await?
            && let Some((provider, transport, cid, model)) = step_conversations.remove(&step.task_id)
        {
            let _ = state.store.create_runtime_job(RuntimeJob {
                    id: String::new(), workspace_id: run.workspace_id.clone(), run_id: Some(run.id.clone()), task_id: step.task_id, job_kind: RuntimeJobKind::Step,
                    status: RuntimeJobStatus::Running, provider, transport, agent_id: step.agent_id, conversation_id: Some(cid), model, effort: None, attempt_count: 1,
                    last_error: None, payload_json: json!({ "legacy_reconstructed": true }), started_at: Utc::now(), updated_at: Utc::now(), finished_at: None,
                }).await;
        }
    }

    Ok(persisted)
}

pub(super) async fn recompile_and_replan_run(state: &AppState, run_id: &str, blocked_task_ids: &HashSet<String>) -> LokiroResult<()> {
    let run = state.store.get_run(run_id).await?;
    let ws_id = run.workspace_id.as_str();
    let tasks = state.store.list_tasks(ws_id, None).await?;
    let edges = state.store.list_edges(ws_id).await?;
    let docs = state.store.list_context_docs(ws_id).await?;
    let new_plan = compile_workflow_with_docs(&tasks, &edges, &docs, &run.compiled_plan.entry_task_ids, &CompileOptions { entry_task_ids: run.compiled_plan.entry_task_ids.clone(), include_pinned_context: true })?;
    state.store.replan_run_preserving_progress(run_id, new_plan, blocked_task_ids).await?;
    Ok(())
}

pub(super) async fn recover_decomposing_job_sync_or_queue(
    state: &AppState, job: &RuntimeJob, workspace_id: &str, run_id: Option<&str>, ag_adapter: Option<&AntigravityConversationAdapter>,
) -> LokiroResult<(Option<(RuntimeJob, TaskNode, String, HashSet<String>, usize)>, Option<RuntimeJob>, usize, bool, bool)> {
    // Returns: (reattach_item, retry_item_job, finalized_count, finalized_flag, failed_flag)
    let parent = match state.store.get_task(&job.task_id).await {
        Ok(t) => t,
        Err(err) => {
            let _ = state.store.finish_runtime_job(&job.id, RuntimeJobStatus::Failed, Some(&err.to_string())).await;
            return Ok((None, None, 0, false, true));
        }
    };

    let existing_children_ids: HashSet<String> = job.payload_json.get("existing_children_ids").and_then(Value::as_array).map(|arr| { arr.iter().filter_map(Value::as_str).map(ToString::to_string).collect() }).unwrap_or_default();
    let current_child_count = state.store.count_task_children(workspace_id, &job.task_id).await.unwrap_or(0);

    let provider = job.provider.unwrap_or(AgentProvider::Antigravity);
    let transport = job.transport.unwrap_or(AgentTransport::AntigravityConversation);
    let agent_id = job.agent_id.clone().unwrap_or_else(|| format!("planner-{}-{}", provider.as_str(), short_id(&job.task_id)));

    // Case A: Children already exist (all slots filled or grew since dispatch).
    if current_child_count >= MAX_CHILDREN_PER_PARENT
        || (!existing_children_ids.is_empty() && current_child_count > existing_children_ids.len())
        || (job.payload_json.get("legacy_reconstructed").and_then(Value::as_bool).unwrap_or(false) && current_child_count > 0)
    {
        let mut summary = parent.metadata.get("decomposition_summary").and_then(Value::as_str).unwrap_or("").to_string();
        let mut resolved_model = job.model.clone();
        if let (Some(ag), Some(cid)) = (ag_adapter, job.conversation_id.as_deref())
            && let Ok(conv) = ag.get_conversation(cid).await
        {
            let (_, conv_summary, conv_model) = extract_conversation_state_and_summary(&conv);
            if summary.is_empty() && !conv_summary.is_empty() { summary = conv_summary; }
            if conv_model.is_some() { resolved_model = conv_model; }
        }
        if summary.is_empty() {
            summary = format!("Recovered completed decomposition for '{}' with {} existing child task(s).", parent.title, current_child_count);
        }
        let telemetry = resolve_model_telemetry(provider, transport, resolved_model, job.effort);
        let effective_existing = if existing_children_ids.is_empty() {
            // Avoid counting human-created children as newly created by planner if unknown.
            state.store.list_tasks(workspace_id, None).await.unwrap_or_default().into_iter().filter(|t| {
                    t.parent_task_id.as_deref() == Some(parent.id.as_str())
                        && t.created_by_type == TaskAuthorType::Human
                }).map(|t| t.id).collect()
        } else { existing_children_ids };
        let outcome = finalize_decompose_outcome(FinalizeDecomposeParams {
            state, workspace_id, run_id, parent: &parent, agent_id: &agent_id, provider, transport, telemetry: &telemetry, conversation_id: job.conversation_id.clone(),
            generated_title: None, summary, prompt_text: None, system_prefix: None, prefix_sha256: None, seen_doc_versions: BTreeMap::new(), existing_children_ids: effective_existing, target_count: 0, recovered: true,
        }).await?;
        let _ = state.store.finish_runtime_job(&job.id, RuntimeJobStatus::Completed, None).await;
        return Ok((None, None, outcome.created_tasks.len(), true, false));
    }

    // Case B: Antigravity ConversationService re-attach check.
    let is_ag_conv = job.transport == Some(AgentTransport::AntigravityConversation)
        || (job.transport.is_none() && job.conversation_id.is_some());
    if is_ag_conv
        && let (Some(ag), Some(cid)) = (ag_adapter, job.conversation_id.as_deref())
        && let Ok(conv) = ag.get_conversation(cid).await
    {
        let (run_state, summary, resolved_model) = extract_conversation_state_and_summary(&conv);
        if run_state == "RUN_STATE_IDLE" {
            let telemetry =
                resolve_model_telemetry(provider, transport, resolved_model.or(job.model.clone()), job.effort);
            let remaining = MAX_CHILDREN_PER_PARENT.saturating_sub(current_child_count);
            let target_count = job.payload_json.get("target_count").and_then(Value::as_u64).map(|v| (v as usize).min(remaining)).unwrap_or(remaining);
            let generated_title = extract_generated_title_from_conversation(&conv);
            let outcome = finalize_decompose_outcome(FinalizeDecomposeParams {
                state, workspace_id, run_id, parent: &parent, agent_id: &agent_id, provider, transport, telemetry: &telemetry, conversation_id: Some(cid.to_string()),
                generated_title, summary, prompt_text: None, system_prefix: None, prefix_sha256: None, seen_doc_versions: BTreeMap::new(), existing_children_ids, target_count, recovered: true,
            }).await?;
            let _ = state.store.finish_runtime_job(&job.id, RuntimeJobStatus::Completed, None).await;
            return Ok((None, None, outcome.created_tasks.len(), true, false));
        }
        if run_state == "RUN_STATE_RUNNING" {
            let remaining = MAX_CHILDREN_PER_PARENT.saturating_sub(current_child_count);
            let target_count = job.payload_json.get("target_count").and_then(Value::as_u64).map(|v| (v as usize).min(remaining)).unwrap_or(remaining);
            return Ok((Some((job.clone(), parent, cid.to_string(), existing_children_ids, target_count)), None, 0, false, false));
        }
    }

    // Case C: Interrupted without re-attachable live conversation -> mark Failed and check retry cap.
    let _ = state.store.finish_runtime_job(&job.id, RuntimeJobStatus::Failed, Some("interrupted by server restart")).await;
    let attempts = state.store.count_runtime_jobs_for_task(run_id, &job.task_id, RuntimeJobKind::Decompose).await?;
    if attempts < MAX_RECOVERY_ATTEMPTS { Ok((None, Some(job.clone()), 0, false, false)) } else {
        let _ = state.store.append_audit_event(
                workspace_id, run_id, Some(&job.task_id), Some(&agent_id), "task.decompose_failed", "system:recovery",
                json!({ "provider": provider, "transport": transport, "conversation_id": job.conversation_id, "error": "recovery attempt limit exceeded", "recovered": true }),
            ).await;
        Ok((None, None, 0, false, true))
    }
}

/// Default step stall timeout in seconds before the watchdog aborts and recovers an inactive worker.
const DEFAULT_STEP_STALL_TIMEOUT_SECS: u64 = 1200;

fn step_stall_timeout() -> Duration {
    std::env::var("LOKIRO_STEP_STALL_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&secs| secs > 0)
        .map(Duration::from_secs)
        .unwrap_or_else(|| Duration::from_secs(DEFAULT_STEP_STALL_TIMEOUT_SECS))
}

/// Triggers idempotent crash/error recovery for a single workflow `run_id`.
pub async fn recover_run(state: &AppState, run_id: &str) -> LokiroResult<RecoveryReport> {
    recover_run_with_options(state, run_id, false).await
}

/// Triggers crash/error recovery for `run_id`. When `force == true`, aborts hung in-memory
/// decompose and step workers, checkpoints any dirty worktrees instead of discarding them,
/// reopens `Paused`/`Failed`/`Cancelled` runs, resets interrupted/failed steps to `Ready`,
/// and re-dispatches cleanly.
pub async fn recover_run_with_options(state: &AppState, run_id: &str, force: bool) -> LokiroResult<RecoveryReport> {
    let recover_lock = state.parent_session_lock("__recover_run__".to_string(), run_id.to_string()).await;
    let _recover_guard = recover_lock.lock_owned().await;

    let mut report = RecoveryReport::default();
    let mut force_aborted_tasks: Vec<String> = Vec::new();

    if force {
        let aborted_decompose_handle = {
            let mut active = state.active_runs.write().await;
            active.retain(|_, handle| !handle.is_finished());
            if let Some(handle) = active.remove(run_id) {
                let was_running = !handle.is_finished();
                handle.abort();
                was_running
            } else {
                false
            }
        };
        force_aborted_tasks = state.abort_in_flight_run_steps(run_id).await;
        report.aborted_stalled_steps += force_aborted_tasks.len();
        if aborted_decompose_handle && force_aborted_tasks.is_empty() {
            report.aborted_stalled_steps += 1;
        }

        // Preserve any dirty worktrees as checkpoint commits before resetting steps.
        let pending_worktrees: Vec<PendingWorktreeMerge> = state.store
            .list_pending_worktree_merges_for_run(run_id)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(record_to_pending_merge)
            .collect();
        for item in pending_worktrees {
            let title = state.store.get_task(&item.task_id).await.map(|t| t.title).unwrap_or_else(|_| item.task_id.clone());
            let _ = checkpoint_or_cleanup_worktree(state, &item, &title, "force_recover").await;
        }

        let _ = state.store.reset_run_recovery_attempts(run_id).await;
        let current_run = state.store.get_run(run_id).await?;
        if matches!(current_run.status, lokiro_core::RunStatus::Paused | lokiro_core::RunStatus::Failed | lokiro_core::RunStatus::Cancelled) {
            let _ = state.store.reopen_run_for_resume(run_id, "human_director:force_recover").await?;
            report.reset_steps += 1;
        }
    } else {
        let mut active = state.active_runs.write().await;
        active.retain(|_, handle| !handle.is_finished());
        if active.contains_key(run_id) { return Ok(RecoveryReport::default()); }
    }

    let run = state.store.get_run(run_id).await?;
    if !matches!(run.status, lokiro_core::RunStatus::Running | lokiro_core::RunStatus::WaitingApproval) { return Ok(report); }

    let rt_state = reconstruct_legacy_run_state_if_needed(state, &run).await?;
    report.expired_approvals = state.store.expire_orphaned_command_approvals(run_id, "server restarted while awaiting command approval").await?;

    let active_jobs = state.store.list_active_runtime_jobs(Some(run_id)).await?;
    let mut decompose_jobs = Vec::new();
    let mut step_jobs = Vec::new();
    for job in active_jobs { match job.job_kind { RuntimeJobKind::Decompose => decompose_jobs.push(job), RuntimeJobKind::Step | RuntimeJobKind::SharedGroup => step_jobs.push(job), } }

    let run_steps = state.store.list_run_steps(run_id).await?;
    if run.status == lokiro_core::RunStatus::Running
        && !rt_state.decomposing
        && decompose_jobs.is_empty()
        && run_steps.is_empty()
    {
        let _ = state.store.update_run_status(run_id, lokiro_core::RunStatus::Completed, "system:recovery").await?;
        report.completed_empty_runs += 1;
        report.recovered_runs = 1;
        let _ = state.store.append_audit_event(&run.workspace_id, Some(run_id), None, None, "run.recovered", "system:recovery", serde_json::to_value(&report).unwrap_or_else(|_| json!({}))).await;
        return Ok(report);
    }

    let ag_adapter = resolve_antigravity_adapter_for_recovery(state).await;
    let run_override = run_model_override(&state.store, run_id).await;
    let use_mock = rt_state.dispatch_mode == RunDispatchMode::Mock;

    // 1. Recover interrupted Decompose jobs.
    let mut bg_reattach_decomposes = Vec::new();
    let mut bg_retry_decomposes = Vec::new();
    let mut finalized_created_total = 0usize;

    for job in &decompose_jobs {
        if force {
            let current_child_count = state.store.count_task_children(&run.workspace_id, &job.task_id).await.unwrap_or(0);
            if current_child_count == 0 {
                let _ = state.store.finish_runtime_job(&job.id, RuntimeJobStatus::Failed, Some("force aborted hung decompose worker")).await;
                report.retried_decomposes += 1;
                bg_retry_decomposes.push(job.clone());
                continue;
            }
        }
        match recover_decomposing_job_sync_or_queue(state, job, &run.workspace_id, Some(run_id), ag_adapter.as_ref()).await
        {
            Ok((reattach_opt, retry_opt, created, finalized, failed)) => {
                finalized_created_total += created;
                if finalized { report.finalized_decomposes += 1; }
                if failed { report.failed_decomposes += 1; }
                if let Some(item) = reattach_opt { report.reattached_decomposes += 1; bg_reattach_decomposes.push(item); }
                if let Some(item) = retry_opt { report.retried_decomposes += 1; bg_retry_decomposes.push(item); }
            }
            Err(err) => {
                tracing::warn!(%run_id, job_id = %job.id, error = %err, "failed to recover decompose job");
                let _ = state.store.finish_runtime_job(&job.id, RuntimeJobStatus::Failed, Some(&err.to_string())).await;
                report.failed_decomposes += 1;
            }
        }
    }

    let mut spawned_bg_decompose = false;
    if !bg_reattach_decomposes.is_empty() || !bg_retry_decomposes.is_empty() {
        spawned_bg_decompose = true;
        let _ = state.store.set_run_decomposing(run_id, true).await;
        let mut still_decomposing: HashSet<String> = HashSet::new();
        for (j, _, _, _, _) in &bg_reattach_decomposes { still_decomposing.insert(j.task_id.clone()); }
        for j in &bg_retry_decomposes { still_decomposing.insert(j.task_id.clone()); }
        let _ = recompile_and_replan_run(state, run_id, &still_decomposing).await;

        let state_c = state.clone();
        let ws_id_c = run.workspace_id.clone();
        let run_id_c = run.id.clone();
        let override_c = run_override.clone();
        let ag_bg = ag_adapter.clone();
        let is_sequential_bg = resolve_run_execution_mode(state, &run.workspace_id, &run.id)
            .await
            .is_sequential_single_window();
        let handle = tokio::spawn(async move {
            let sem = Arc::new(Semaphore::new(if is_sequential_bg { 1 } else { MAX_PARALLEL_DECOMPOSES }));
            let mut join_set: JoinSet<(String, usize)> = JoinSet::new();

            if let Some(ag) = ag_bg {
                for (job, parent, cid, existing_ids, target_count) in bg_reattach_decomposes {
                    let sem_c = Arc::clone(&sem);
                    let st = state_c.clone();
                    let ws = ws_id_c.clone();
                    let rid = run_id_c.clone();
                    let ag_c = ag.clone();
                    join_set.spawn(async move {
                        let _permit = sem_c.acquire_owned().await;
                        let provider = job.provider.unwrap_or(AgentProvider::Antigravity);
                        let transport = job.transport.unwrap_or(AgentTransport::AntigravityConversation);
                        let agent_id = job.agent_id.clone().unwrap_or_else(|| { format!("planner-{}-{}", provider.as_str(), short_id(&job.task_id)) });
                        let step_id = format!("decompose-{}", short_id(&job.task_id));
                        let outcome_res = attach_and_drain_events(&ag_c, step_id, job.task_id.clone(), cid.clone(), job.model.clone()).await;
                        let mut created = 0usize;
                        match outcome_res {
                            Ok(outcome) => {
                                let eff_model = outcome.raw_output.as_ref().and_then(|v| {
                                        v.get("effective_model").or_else(|| v.get("resolved_model")).and_then(Value::as_str)
                                    }).map(ToString::to_string).or_else(|| job.model.clone());
                                let telemetry = resolve_model_telemetry(provider, transport, eff_model, job.effort);
                                let generated_title =
                                    extract_generated_title_from_outcome(&outcome);
                                match finalize_decompose_outcome(FinalizeDecomposeParams {
                                    state: &st, workspace_id: &ws, run_id: Some(&rid), parent: &parent, agent_id: &agent_id, provider, transport, telemetry: &telemetry,
                                    conversation_id: Some(cid), generated_title, summary: outcome.summary, prompt_text: None, system_prefix: None, prefix_sha256: None,
                                    seen_doc_versions: BTreeMap::new(), existing_children_ids: existing_ids, target_count, recovered: true,
                                }).await
                                {
                                    Ok(dec) => {
                                        created = dec.created_tasks.len();
                                        let _ = st.store.finish_runtime_job(&job.id, RuntimeJobStatus::Completed, None).await;
                                    }
                                    Err(err) => {
                                        let _ = st.store.finish_runtime_job(&job.id, RuntimeJobStatus::Failed, Some(&err.to_string())).await;
                                    }
                                }
                            }
                            Err(err) => { let _ = st.store.finish_runtime_job(&job.id, RuntimeJobStatus::Failed, Some(&err.to_string())).await; }
                        }
                        (job.task_id, created)
                    });
                }
            }

            for job in bg_retry_decomposes {
                let sem_c = Arc::clone(&sem);
                let st = state_c.clone();
                let ws = ws_id_c.clone();
                let rid = run_id_c.clone();
                let ov = override_c.clone();
                join_set.spawn(async move {
                    let _permit = sem_c.acquire_owned().await;
                    let requested = job.payload_json.get("requested_count").and_then(Value::as_u64).map(|v| v as usize);
                    let hint = job.payload_json.get("hint").and_then(Value::as_str).map(ToString::to_string);
                    let job_mock = job.payload_json.get("use_mock").and_then(Value::as_bool).unwrap_or(use_mock);
                    let created = decompose_task_top_down_in_run(
                        &st, &ws, Some(&rid), &job.task_id, requested, hint.as_deref(), job_mock, ov.as_ref(), None,
                    ).await.map(|o| o.created_tasks.len()).unwrap_or(0);
                    (job.task_id, created)
                });
            }

            let mut total_created = finalized_created_total;
            while let Some(joined) = join_set.join_next().await {
                if let Ok((tid, created)) = joined {
                    still_decomposing.remove(&tid);
                    total_created += created;
                    if let Ok(latest) = state_c.store.get_run(&run_id_c).await
                        && !matches!(latest.status, lokiro_core::RunStatus::Running | lokiro_core::RunStatus::WaitingApproval)
                    { join_set.abort_all(); break; }
                    let _ = recompile_and_replan_run(&state_c, &run_id_c, &still_decomposing).await;
                    if !is_sequential_bg {
                        if use_mock { let _ = dispatch_mock_run(&state_c, &run_id_c).await; } else { let _ = dispatch_live_run(&state_c, &run_id_c).await; }
                    }
                }
            }

            let _ = state_c.store.set_run_decomposing(&run_id_c, false).await;
            let _ = state_c.store.advance_run(&run_id_c).await;
            let _ = state_c.store.append_audit_event(&ws_id_c, Some(&run_id_c), None, None, "run.decomposing_completed", "system:recovery", json!({ "created_subtasks": total_created, "recovered": true })).await;
            if use_mock { let _ = dispatch_mock_run(&state_c, &run_id_c).await; } else { let _ = dispatch_live_run(&state_c, &run_id_c).await; }
            state_c.active_runs.write().await.remove(&run_id_c);
        });
        state.active_runs.write().await.insert(run_id.to_string(), handle);
    } else if rt_state.decomposing || !decompose_jobs.is_empty() {
        let _ = recompile_and_replan_run(state, run_id, &HashSet::new()).await;
        let _ = state.store.set_run_decomposing(run_id, false).await;
        let _ = state.store.advance_run(run_id).await;
        let _ = state.store.append_audit_event(&run.workspace_id, Some(run_id), None, None, "run.decomposing_completed", "system:recovery", json!({ "created_subtasks": finalized_created_total, "recovered": true })).await;
    }

    // 2. Recover interrupted Step / SharedGroup jobs & stuck claimed/running steps.
    let mut step_job_by_task: HashMap<String, RuntimeJob> = HashMap::new();
    for job in step_jobs { step_job_by_task.insert(job.task_id.clone(), job); }
    let mut interrupted_task_ids: BTreeSet<String> = step_job_by_task.keys().cloned().collect();
    for tid in &force_aborted_tasks { interrupted_task_ids.insert(tid.clone()); }
    let step_status_by_task: HashMap<&str, TaskStatus> = run_steps.iter().map(|s| (s.task_id.as_str(), s.status)).collect();
    let deps_by_task: HashMap<&str, &[String]> = run.compiled_plan.tasks.iter().map(|p| (p.task_id.as_str(), p.depends_on_task_ids.as_slice())).collect();
    for step in &run_steps {
        let deps_satisfied = deps_by_task.get(step.task_id.as_str()).is_none_or(|deps| {
            deps.iter().all(|dep| step_status_by_task.get(dep.as_str()).is_none_or(|st| *st == TaskStatus::Done))
        });
        if matches!(step.status, TaskStatus::Claimed | TaskStatus::Running)
            || (force && deps_satisfied && matches!(step.status, TaskStatus::Failed | TaskStatus::Cancelled))
        {
            interrupted_task_ids.insert(step.task_id.clone());
        }
    }

    let latest_run = state.store.get_run(run_id).await.unwrap_or(run);
    for task_id in interrupted_task_ids {
        { let in_flight = state.in_flight_steps.lock().await; if in_flight.contains(&(run_id.to_string(), task_id.clone())) { continue; } }
        let job_opt = step_job_by_task.remove(&task_id);
        let task_opt = state.store.get_task(&task_id).await.ok();
        let step_opt = run_steps.iter().find(|s| s.task_id == task_id);

        if let Some(ref task) = task_opt {
            let task_recoverable = if force {
                matches!(task.status, TaskStatus::Claimed | TaskStatus::Running | TaskStatus::Failed | TaskStatus::Cancelled)
            } else {
                matches!(task.status, TaskStatus::Claimed | TaskStatus::Running)
            };
            if !task_recoverable {
                if let Some(ref job) = job_opt {
                    let _ = state.store.finish_runtime_job(&job.id, RuntimeJobStatus::Completed, None).await;
                }
                continue;
            }
        }

        if !force
            && let Some(ref job) = job_opt
            && (job.transport == Some(AgentTransport::AntigravityConversation) || (job.transport.is_none() && job.conversation_id.is_some()))
            && let (Some(ag), Some(cid), Some(task)) = (ag_adapter.as_ref(), job.conversation_id.as_deref(), task_opt.as_ref())
            && let Ok(conv) = ag.get_conversation(cid).await
        {
            let (conv_state, summary, _) = extract_conversation_state_and_summary(&conv);
            let agent_id = job.agent_id.clone().or_else(|| step_opt.and_then(|s| s.agent_id.clone())).unwrap_or_else(|| format!("live-recovered-{}", short_id(&task_id)));
            if conv_state == "RUN_STATE_IDLE" {
                let worktree_pair = take_pending_worktree_merge_item(&state.store, run_id, &task_id).await.map(|p| (p.worktree, p.target_branch));
                match reconcile_task_outcome(state, &latest_run.workspace_id, run_id, &latest_run.compiled_plan, task, &agent_id, &summary, worktree_pair).await
                {
                    Ok(()) => { let _ = state.store.finish_runtime_job(&job.id, RuntimeJobStatus::Completed, None) .await; }
                    Err(err) => { let _ = state.store.finish_runtime_job(&job.id, RuntimeJobStatus::Failed, Some(&err.to_string())).await; }
                }
                report.reattached_steps += 1;
                continue;
            } else if conv_state == "RUN_STATE_RUNNING" {
                let can_claim = { let mut in_flight = state.in_flight_steps.lock().await; in_flight.insert((run_id.to_string(), task_id.clone())) };
                if can_claim {
                    let st = state.clone();
                    let ag_c = ag.clone();
                    let job_c = job.clone();
                    let task_c = task.clone();
                    let plan_c = latest_run.compiled_plan.clone();
                    let ws_c = latest_run.workspace_id.clone();
                    let rid_c = latest_run.id.clone();
                    let step_id_c = step_opt.map(|s| s.id.clone()).unwrap_or_else(|| format!("step-{}", short_id(&task_id)));
                    let cid_c = cid.to_string();
                    let rid_for_reg = rid_c.clone();
                    let tid_for_reg = task_c.id.clone();
                    let handle = tokio::spawn(async move {
                        let res = attach_and_drain_events(&ag_c, step_id_c, task_c.id.clone(), cid_c, job_c.model.clone()).await;
                        match res {
                            Ok(outcome) => {
                                let wt_pair =
                                    take_pending_worktree_merge_item(&st.store, &rid_c, &task_c.id).await.map(|p| (p.worktree, p.target_branch));
                                match reconcile_task_outcome(&st, &ws_c, &rid_c, &plan_c, &task_c, &agent_id, &outcome.summary, wt_pair).await
                                {
                                    Ok(()) => { let _ = st.store.finish_runtime_job(&job_c.id, RuntimeJobStatus::Completed, None).await; }
                                    Err(err) => {
                                        let _ = st.store.finish_runtime_job(&job_c.id, RuntimeJobStatus::Failed, Some(&err.to_string())).await;
                                    }
                                }
                            }
                            Err(err) => {
                                let _ = st.store.finish_runtime_job(&job_c.id, RuntimeJobStatus::Failed, Some(&err.to_string())).await;
                                handle_worker_step_error(&st, &ws_c, &rid_c, &task_c.id, &agent_id, &err).await;
                            }
                        }
                        st.finish_in_flight_steps(&[(rid_c, task_c.id)]).await;
                    });
                    state.register_in_flight_step_handle(&rid_for_reg, &tid_for_reg, handle.abort_handle()).await;
                    report.reattached_steps += 1;
                    continue;
                }
            }
        }

        if let Some(ref job) = job_opt {
            let reason = if force { "force aborted hung worker" } else { "interrupted by server restart" };
            let _ = state.store.finish_runtime_job(&job.id, RuntimeJobStatus::Failed, Some(reason)).await;
        }
        let step_attempts = state.store.count_runtime_jobs_for_task(Some(run_id), &task_id, RuntimeJobKind::Step).await?
            + state.store.count_runtime_jobs_for_task(Some(run_id), &task_id, RuntimeJobKind::SharedGroup).await?;
        let agent_id = job_opt.as_ref().and_then(|j| j.agent_id.clone()).or_else(|| step_opt.and_then(|s| s.agent_id.clone())).unwrap_or_else(|| "system:recovery".to_string());

        if force || step_attempts < MAX_RECOVERY_ATTEMPTS {
            let reason = if force { "force recovered and re-dispatched" } else { "recovered after server restart" };
            if state.store.reset_step_to_ready_for_recovery(&latest_run.workspace_id, run_id, &task_id, reason, force).await?
            { let _ = state.lease_mgr.release_for_task(&task_id); report.reset_steps += 1; }
        } else {
            let _ = state.store.release_or_fail_task(&latest_run.workspace_id, Some(run_id), &task_id, &agent_id, true, "recovery attempt limit exceeded after server restart").await;
            let _ = state.lease_mgr.release_for_task(&task_id);
            report.reset_steps += 1;
        }
    }

    let _ = state.store.advance_run(run_id).await;
    state.reconcile_workspace_leases(&latest_run.workspace_id).await;

    // Reset any worktree conflict left in `resolving` across server restart so it can be retried.
    for rec in state.store.list_worktree_merge_conflicts(&latest_run.workspace_id, Some(run_id)).await.unwrap_or_default()
    {
        let guard_key = AppState::conflict_guard_key(&rec.run_id, &rec.incoming_task_id);
        let is_in_flight = state.in_flight_conflicts.lock().await.contains(&guard_key);
        if rec.status == WorktreeConflictStatus::Resolving && !is_in_flight {
            let _ = state.store.update_worktree_merge_conflict_status(&rec.id, WorktreeConflictStatus::Escalated, None, None, None, Some("conflict resolution interrupted by server restart; ready for retry")).await;
        }
    }
    if report.has_activity() {
        report.recovered_runs = 1;
        if !force {
            let _ = state.store.increment_run_recovery_attempts(run_id, None).await;
        }
        let _ = state.store.append_audit_event(&latest_run.workspace_id, Some(run_id), None, None, "run.recovered", "system:recovery", serde_json::to_value(&report).unwrap_or_else(|_| json!({}))).await;
    }

    if !spawned_bg_decompose
        && let Ok(refreshed_run) = state.store.get_run(run_id).await
    {
        if refreshed_run.status == lokiro_core::RunStatus::Running {
            let effective_mode = if rt_state.dispatch_mode == RunDispatchMode::None {
                resolve_dispatch_mode_for_resume(state, run_id).await
            } else {
                rt_state.dispatch_mode
            };
            if effective_mode != RunDispatchMode::None {
                mark_ready_steps_deferred_if_in_flight(state, run_id).await;
            }
            dispatch_run_for_mode(state, run_id, effective_mode, if force { "recover_run_force" } else { "recover_run" }).await;
        }
        if matches!(refreshed_run.status, lokiro_core::RunStatus::Running | lokiro_core::RunStatus::WaitingApproval)
            && is_run_turbo_mode(state, &refreshed_run.workspace_id, run_id).await
        {
            let pending = state
                .store
                .list_approvals(&refreshed_run.workspace_id, Some(ApprovalStatus::Pending))
                .await
                .unwrap_or_default();
            let mut has_actionable_turbo_approval = false;
            for app in pending {
                if app.run_id.as_deref() == Some(run_id)
                    && is_turbo_reviewable_kind(app.kind)
                    && !state.is_turbo_approval_escalated(&app.id).await
                {
                    has_actionable_turbo_approval = true;
                    break;
                }
            }
            if has_actionable_turbo_approval {
                let state_c = state.clone();
                let rid_c = run_id.to_string();
                tokio::spawn(async move {
                    sweep_turbo_pending_approvals_for_run(&state_c, &rid_c).await;
                });
            }
        }
    }

    Ok(report)
}

/// Recovers all interrupted runs and standalone decompose jobs at orchestrator startup.
pub async fn recover_orchestrator_state(state: &AppState) -> LokiroResult<RecoveryReport> {
    let mut aggregate = RecoveryReport::default();
    let active_runs = state.store.list_active_runs_all_workspaces().await?;
    for run in active_runs {
        match recover_run(state, &run.id).await {
            Ok(rep) => {
                aggregate.recovered_runs += rep.recovered_runs;
                aggregate.reattached_decomposes += rep.reattached_decomposes;
                aggregate.finalized_decomposes += rep.finalized_decomposes;
                aggregate.retried_decomposes += rep.retried_decomposes;
                aggregate.failed_decomposes += rep.failed_decomposes;
                aggregate.reattached_steps += rep.reattached_steps;
                aggregate.reset_steps += rep.reset_steps;
                aggregate.aborted_stalled_steps += rep.aborted_stalled_steps;
                aggregate.completed_empty_runs += rep.completed_empty_runs;
                aggregate.expired_approvals += rep.expired_approvals;
            }
            Err(err) => { tracing::warn!(run_id = %run.id, error = %err, "startup run recovery failed"); }
        }
    }

    // Recover standalone (run_id IS NULL) interrupted Decompose jobs.
    let remaining_jobs = state.store.list_active_runtime_jobs(None).await?;
    let standalone_decomposes: Vec<RuntimeJob> = remaining_jobs.into_iter().filter(|j| j.run_id.is_none() && j.job_kind == RuntimeJobKind::Decompose).collect();
    if !standalone_decomposes.is_empty() {
        let ag_adapter = resolve_antigravity_adapter_for_recovery(state).await;
        for job in standalone_decomposes {
            let ws_id = job.workspace_id.clone();
            match recover_decomposing_job_sync_or_queue(state, &job, &ws_id, None, ag_adapter.as_ref()).await
            {
                Ok((Some((re_job, parent, cid, existing_ids, target_count)), _, _, _, _)) => {
                    if let Some(ag) = ag_adapter.clone() {
                        aggregate.reattached_decomposes += 1;
                        let st = state.clone();
                        tokio::spawn(async move {
                            let provider = re_job.provider.unwrap_or(AgentProvider::Antigravity);
                            let transport = re_job.transport.unwrap_or(AgentTransport::AntigravityConversation);
                            let agent_id = re_job.agent_id.clone().unwrap_or_else(|| { format!("planner-{}-{}", provider.as_str(), short_id(&re_job.task_id)) });
                            let (events_tx, mut events_rx) = mpsc::channel(16);
                            let relay = tokio::spawn(async move { while events_rx.recv().await.is_some() {} });
                            let step_id = format!("decompose-{}", short_id(&re_job.task_id));
                            match ag.attach_and_wait(step_id, re_job.task_id.clone(), cid.clone(), re_job.model.clone(), events_tx).await
                            {
                                Ok(outcome) => {
                                    let _ = relay.await;
                                    let telemetry = resolve_model_telemetry(provider, transport, re_job.model.clone(), re_job.effort);
                                    let generated_title =
                                        extract_generated_title_from_outcome(&outcome);
                                    match finalize_decompose_outcome(FinalizeDecomposeParams {
                                        state: &st, workspace_id: &ws_id, run_id: None, parent: &parent, agent_id: &agent_id, provider, transport, telemetry: &telemetry,
                                        conversation_id: Some(cid), generated_title, summary: outcome.summary, prompt_text: None, system_prefix: None, prefix_sha256: None,
                                        seen_doc_versions: BTreeMap::new(), existing_children_ids: existing_ids, target_count, recovered: true,
                                    }).await
                                    {
                                        Ok(_) => { let _ = st.store.finish_runtime_job(&re_job.id, RuntimeJobStatus::Completed, None).await; }
                                        Err(err) => {
                                            let _ = st.store.finish_runtime_job(&re_job.id, RuntimeJobStatus::Failed, Some(&err.to_string())).await;
                                        }
                                    }
                                }
                                Err(err) => {
                                    let _ = relay.await;
                                    let _ = st.store.finish_runtime_job(&re_job.id, RuntimeJobStatus::Failed, Some(&err.to_string())).await;
                                }
                            }
                        });
                    } else {
                        let _ = state.store.finish_runtime_job(&re_job.id, RuntimeJobStatus::Failed, Some("interrupted by server restart")).await;
                    }
                }
                Ok((_, Some(retry_job), _, _, _)) => {
                    let _ = state.store.finish_runtime_job(&retry_job.id, RuntimeJobStatus::Failed, Some("interrupted by server restart")).await;
                    aggregate.failed_decomposes += 1;
                }
                Ok((_, _, _, finalized, failed)) => {
                    if finalized { aggregate.finalized_decomposes += 1; }
                    if failed { aggregate.failed_decomposes += 1; }
                }
                Err(_) => {
                    let _ = state.store.finish_runtime_job(&job.id, RuntimeJobStatus::Failed, Some("interrupted by server restart")).await;
                }
            }
        }
    }

    Ok(aggregate)
}

pub(super) async fn run_watchdog_tick(state: &AppState) {
    // 0. Detect and abort locally stalled in-flight step workers past `LOKIRO_STEP_STALL_TIMEOUT_SECS`.
    let stalled_steps = state.list_stalled_in_flight_steps(step_stall_timeout()).await;
    let mut stalled_runs: BTreeSet<String> = BTreeSet::new();
    for (rid, tid, idle) in stalled_steps {
        if state.abort_in_flight_step(&rid, &tid).await {
            let reason = format!("step stalled with no activity for {}s", idle.as_secs());
            if let Ok(Some(rec)) = state.store.get_pending_worktree_merge(&rid, &tid).await {
                let item = record_to_pending_merge(rec);
                let title = state.store.get_task(&tid).await.map(|t| t.title).unwrap_or_else(|_| tid.clone());
                let _ = checkpoint_or_cleanup_worktree(state, &item, &title, "watchdog_stalled").await;
            }
            if let Ok(run) = state.store.get_run(&rid).await {
                let _ = state.store.append_audit_event(
                    &run.workspace_id, Some(&rid), Some(&tid), None, "run.step_stalled", "system:watchdog",
                    json!({ "idle_secs": idle.as_secs(), "reason": &reason }),
                ).await;
            }
            if let Ok(jobs) = state.store.list_active_runtime_jobs(Some(&rid)).await {
                for job in jobs.into_iter().filter(|j| j.task_id == tid) {
                    let _ = state.store.finish_runtime_job(&job.id, RuntimeJobStatus::Failed, Some(&reason)).await;
                }
            }
            stalled_runs.insert(rid);
        }
    }
    for rid in stalled_runs {
        if let Err(err) = recover_run(state, &rid).await {
            tracing::debug!(run_id = %rid, error = %err, "watchdog stall recovery failed");
        }
    }

    let Ok(active_runs) = state.store.list_active_runs_all_workspaces().await else { return; };

    { let mut guard = state.active_runs.write().await; guard.retain(|_, h| !h.is_finished()); }

    for run in active_runs {
        if state.active_runs.read().await.contains_key(&run.id) { continue; }
        let rt = state.store.get_run_runtime_state(&run.id).await.ok().flatten();
        let active_jobs = state.store.list_active_runtime_jobs(Some(&run.id)).await.unwrap_or_default();
        let steps = state.store.list_run_steps(&run.id).await.unwrap_or_default();

        let has_stuck_step = {
            let in_flight = state.in_flight_steps.lock().await;
            run.status == lokiro_core::RunStatus::Running
                && steps.iter().any(|s| { matches!(s.status, TaskStatus::Claimed | TaskStatus::Running) && !in_flight.contains(&(run.id.clone(), s.task_id.clone())) })
        };
        let is_legacy = rt.is_none();
        let is_stuck_decomposing = rt.as_ref().is_some_and(|s| s.decomposing);
        let is_empty_zombie = run.status == lokiro_core::RunStatus::Running
            && steps.is_empty()
            && !is_stuck_decomposing
            && active_jobs.is_empty();

        if is_legacy || is_stuck_decomposing || !active_jobs.is_empty() || has_stuck_step || is_empty_zombie {
            if let Err(err) = recover_run(state, &run.id).await {
                tracing::debug!(run_id = %run.id, error = %err, "watchdog run recovery skipped/failed");
            }
            continue;
        }

        // Self-healing safeguard: if an active run (`Running` or `WaitingApproval`) has ready steps,
        // unlockable blocked steps, or all steps in `Done`/`Cancelled` with zero in-flight workers,
        // advance DAG dependencies and dispatch ready work (or complete).
        if matches!(run.status, lokiro_core::RunStatus::Running | lokiro_core::RunStatus::WaitingApproval) {
            let all_steps_terminal = !steps.is_empty()
                && steps.iter().all(|s| matches!(s.status, TaskStatus::Done | TaskStatus::Cancelled));
            let has_ready_steps = run.status == lokiro_core::RunStatus::Running
                && steps.iter().any(|s| s.status == TaskStatus::Ready);
            let has_unlockable_blocked = steps.iter().any(|s| {
                s.status == TaskStatus::Blocked
                    && s.started_at.is_none()
                    && run.compiled_plan.tasks.iter().find(|p| p.task_id == s.task_id).is_none_or(|p| {
                        p.depends_on_task_ids.iter().all(|dep| {
                            steps.iter().find(|ds| ds.task_id == *dep)
                                .is_none_or(|ds| matches!(ds.status, TaskStatus::Done | TaskStatus::Cancelled))
                        })
                    })
            });
            if all_steps_terminal || has_ready_steps || has_unlockable_blocked {
                let any_in_flight = {
                    let in_flight = state.in_flight_steps.lock().await;
                    steps.iter().any(|s| in_flight.contains(&(run.id.clone(), s.task_id.clone())))
                };
                if !any_in_flight
                    && !run_has_merge_or_conflict_blockers(state, &run.workspace_id, &run.id).await
                    && !run_has_pending_dialogue_escalation(state, &run.workspace_id, &run.id).await
                {
                    let has_pending_run_approval = state.store.list_approvals(&run.workspace_id, Some(ApprovalStatus::Pending)).await.unwrap_or_default().iter().any(|a| {
                            a.run_id.as_deref() == Some(run.id.as_str())
                                && matches!(a.kind, ApprovalKind::TaskCompletion | ApprovalKind::FileConflictOverride)
                        });
                    if has_ready_steps || !has_pending_run_approval {
                        advance_and_dispatch_run(state, &run.workspace_id, &run.id).await;
                    }
                }
            }

            if is_run_turbo_mode(state, &run.workspace_id, &run.id).await {
                let pending = state
                    .store
                    .list_approvals(&run.workspace_id, Some(ApprovalStatus::Pending))
                    .await
                    .unwrap_or_default();
                let mut needs_turbo_sweep = false;
                for app in pending {
                    if app.run_id.as_deref() == Some(run.id.as_str())
                        && is_turbo_reviewable_kind(app.kind)
                        && !state.is_turbo_approval_escalated(&app.id).await
                        && !state.in_flight_turbo_reviews.lock().await.contains(&app.id)
                    {
                        needs_turbo_sweep = true;
                        break;
                    }
                }
                if needs_turbo_sweep {
                    let state_c = state.clone();
                    let rid_c = run.id.clone();
                    tokio::spawn(async move {
                        sweep_turbo_pending_approvals_for_run(&state_c, &rid_c).await;
                    });
                }
            }
        }
    }
}

pub(super) async fn handle_worker_step_error(state: &AppState, workspace_id: &str, run_id: &str, task_id: &str, fallback_agent_id: &str, err: &LokiroError) {
    let run = state.store.get_run(run_id).await.ok();
    let task = state.store.get_task(task_id).await.ok();
    let step_agent_id = state.store.list_run_steps(run_id).await.ok().and_then(|steps| steps.into_iter().find(|s| s.task_id == task_id)).and_then(|s| s.agent_id);

    if run.as_ref().is_some_and(|r| {
        matches!(r.status, lokiro_core::RunStatus::Cancelled | lokiro_core::RunStatus::Completed | lokiro_core::RunStatus::Failed)
    }) {
        return;
    }

    if task.as_ref().is_some_and(|t| {
        matches!(t.status, TaskStatus::Done | TaskStatus::InReview | TaskStatus::Cancelled | TaskStatus::Failed)
    }) {
        return;
    }

    // Never clobber a task owned by a different run or external agent.
    if let Some(owner) = task.as_ref().and_then(|t| t.assigned_agent_id.as_deref()) {
        let owned_by_this_step =
            owner == fallback_agent_id || step_agent_id.as_deref() == Some(owner);
        if !owned_by_this_step { return; }
    }

    let agent_id = task.as_ref().and_then(|t| t.assigned_agent_id.clone()).or(step_agent_id).unwrap_or_else(|| fallback_agent_id.to_string());

    if run.as_ref().is_some_and(|r| r.status == lokiro_core::RunStatus::Paused)
    {
        if task.as_ref().is_some_and(|t| {
            matches!(t.status, TaskStatus::Claimed | TaskStatus::Running)
                && t.assigned_agent_id.as_deref() == Some(agent_id.as_str())
        }) {
            let _ = state.store.release_or_fail_task(workspace_id, Some(run_id), task_id, &agent_id, false, "workflow run paused").await;
            let _ = state.lease_mgr.release_for_task(task_id);
            state.reconcile_workspace_leases(workspace_id).await;
        }
        return;
    }

    // Transient contention errors (concurrent claim race, overlapping SharedLock file lease,
    // already-handed-off task, non-running run) must never fail a task or clobber active work.
    if matches!(err, LokiroError::Conflict(_) | LokiroError::LeaseDenied(_)) { return; }

    let _ = state.store.release_or_fail_task(workspace_id, Some(run_id), task_id, &agent_id, true, &err.to_string()).await;
    let _ = state.lease_mgr.release_for_task(task_id);
    state.reconcile_workspace_leases(workspace_id).await;
}

pub(super) fn in_flight_approval_merges() -> &'static tokio::sync::Mutex<HashMap<(String, String), usize>> {
    static MAP: std::sync::OnceLock<tokio::sync::Mutex<HashMap<(String, String), usize>>> =
        std::sync::OnceLock::new();
    MAP.get_or_init(|| tokio::sync::Mutex::new(HashMap::new()))
}

pub(crate) async fn mark_approval_merge_pending(run_id: &str, task_id: &str) {
    let mut guard = in_flight_approval_merges().lock().await;
    *guard.entry((run_id.to_string(), task_id.to_string())).or_insert(0) += 1;
}

pub(crate) async fn clear_approval_merge_pending(run_id: &str, task_id: &str) {
    let mut guard = in_flight_approval_merges().lock().await;
    let key = (run_id.to_string(), task_id.to_string());
    if let Some(count) = guard.get_mut(&key) { if *count <= 1 { guard.remove(&key); } else { *count -= 1; } }
}

pub(super) fn is_merge_already_in_flight_err(err: &LokiroError) -> bool {
    matches!(err, LokiroError::Conflict(msg) if msg.contains("already in flight"))
}

async fn run_has_in_flight_merges_with_steps(
    state: &AppState, run_id: &str, cached_task_ids: &mut Option<HashSet<String>>,
) -> bool {
    let has_approval_candidate = {
        let pending_approvals = in_flight_approval_merges().lock().await;
        pending_approvals.keys().any(|(rid, _)| rid == run_id)
    };
    let conflict_prefix = format!("{run_id}:");
    let has_conflict_candidate = {
        let in_flight_conf = state.in_flight_conflicts.lock().await;
        in_flight_conf.iter().any(|k| k.starts_with(&conflict_prefix))
    };
    if !has_approval_candidate && !has_conflict_candidate {
        return false;
    }

    if cached_task_ids.is_none() {
        let steps = state.store.list_run_steps(run_id).await.unwrap_or_default();
        *cached_task_ids = Some(steps.into_iter().map(|s| s.task_id).collect());
    }
    let run_task_ids = cached_task_ids.as_ref().expect("populated above");

    if has_approval_candidate {
        let pending_approvals = in_flight_approval_merges().lock().await;
        if run_task_ids.iter().any(|tid| pending_approvals.contains_key(&(run_id.to_string(), tid.clone()))) {
            return true;
        }
    }
    if has_conflict_candidate {
        let in_flight_conf = state.in_flight_conflicts.lock().await;
        if run_task_ids.iter().any(|tid| in_flight_conf.contains(&AppState::conflict_guard_key(run_id, tid))) {
            return true;
        }
    }
    false
}

pub(super) async fn run_has_in_flight_merges(state: &AppState, run_id: &str) -> bool {
    let mut cached = None;
    run_has_in_flight_merges_with_steps(state, run_id, &mut cached).await
}

pub(super) async fn run_has_merge_or_conflict_blockers(state: &AppState, workspace_id: &str, run_id: &str) -> bool {
    let mut cached_task_ids: Option<HashSet<String>> = None;
    if run_has_in_flight_merges_with_steps(state, run_id, &mut cached_task_ids).await {
        return true;
    }
    if let Ok(conflicts) = state.store.list_worktree_merge_conflicts(workspace_id, Some(run_id)).await {
        let active_conflicts: Vec<&WorktreeMergeConflictRecord> = conflicts
            .iter()
            .filter(|c| matches!(c.status, WorktreeConflictStatus::Resolving | WorktreeConflictStatus::Escalated))
            .collect();
        if !active_conflicts.is_empty() {
            if cached_task_ids.is_none() {
                let steps = state.store.list_run_steps(run_id).await.unwrap_or_default();
                cached_task_ids = Some(steps.into_iter().map(|s| s.task_id).collect());
            }
            let run_task_ids = cached_task_ids.as_ref().expect("populated above");
            if active_conflicts.iter().any(|c| run_task_ids.contains(c.incoming_task_id.as_str())) {
                return true;
            }
        }
    }
    if let Ok(approvals) = state.store.list_approvals(workspace_id, Some(ApprovalStatus::Pending)).await
        && approvals.iter().any(|a| { a.run_id.as_deref() == Some(run_id) && a.kind == ApprovalKind::FileConflictOverride })
    {
        return true;
    }
    false
}

pub(super) async fn advance_run_for_in_review_task(state: &AppState, workspace_id: &str, run_id: &str, task_id: &str) {
    // Only synchronize `Running -> WaitingApproval` if the task is STILL `InReview`.
    // If a human already approved it, `handle_approval_resolved` owns advancing DAG progress strictly
    // AFTER the deferred worktree merge / conflict resolution finishes.
    if let Ok(latest) = state.store.get_task(task_id).await
        && latest.status == TaskStatus::InReview
        && !run_has_merge_or_conflict_blockers(state, workspace_id, run_id).await
        && !run_has_pending_dialogue_escalation(state, workspace_id, run_id).await
    {
        let _ = state.store.advance_run(run_id).await;
    }
}

pub(super) async fn dispatch_run_for_mode(state: &AppState, run_id: &str, mode: RunDispatchMode, context: &str) {
    match mode {
        RunDispatchMode::Mock => {
            if let Err(err) = dispatch_mock_run(state, run_id).await {
                tracing::warn!(run_id = %run_id, context, error = %err, "dispatch_mock_run failed");
            }
        }
        RunDispatchMode::Live => {
            if let Err(err) = dispatch_live_run(state, run_id).await {
                tracing::warn!(run_id = %run_id, context, error = %err, "dispatch_live_run failed");
            }
        }
        RunDispatchMode::None => {}
    }
}

/// Per-`run_id` single-flight / coalesced advance-and-dispatch executor.
///
/// Guarantees at most one active pass per `run_id` while coalescing burst triggers into a single
/// trailing rerun so high-frequency handoff/step-completed/task-updated bursts never drop a wakeup
/// and never stampede `advance_run` + `dispatch_live_run`.
pub(super) async fn coalesced_advance_and_dispatch(
    state: &AppState, run_id: &str, mut advance: bool, mut workspace_id: Option<String>, context: &str,
) {
    let Some(mut guard) = state.try_begin_coalesced_dispatch(run_id, advance, workspace_id.as_deref(), context) else {
        return;
    };
    let mut cur_context = context.to_string();
    loop {
        // Wait for any in-flight terminal cleanup (e.g. `run.failed` worktree checkpointing)
        // on this same `run_id` to finish before advancing or dispatching workers.
        {
            let lifecycle = state.run_lifecycle_lock(run_id).await;
            let _lifecycle_guard = lifecycle.lock().await;
        }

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
                if !has_in_flight_merges
                    && let Err(err) = state.store.advance_run(run_id).await
                {
                    tracing::debug!(run_id = %run_id, context = %cur_context, error = %err, "coalesced advance_run failed");
                }
                if let Some(ref ws_id) = workspace_id {
                    state.reconcile_workspace_leases(ws_id).await;
                }
                // Even while one branch has an in-flight merge, immediately dispatch any
                // independent branches whose steps are already Ready.
                let mode = run_dispatch_mode(&state.store, run_id).await;
                dispatch_run_for_mode(state, run_id, mode, &cur_context).await;
            }
        } else {
            let mode = run_dispatch_mode(&state.store, run_id).await;
            dispatch_run_for_mode(state, run_id, mode, &cur_context).await;
        }

        match guard.finish_or_take_next() {
            Some((next_advance, next_ws, next_ctx)) => {
                advance = next_advance;
                workspace_id = next_ws;
                cur_context = next_ctx;
            }
            None => break,
        }
    }
}

pub(super) async fn mark_ready_steps_deferred_if_in_flight(state: &AppState, run_id: &str) {
    let has_in_flight_for_run = {
        let in_flight = state.in_flight_steps.lock().await;
        in_flight.iter().any(|(rid, _)| rid == run_id)
    };
    if !has_in_flight_for_run { return; }
    let Ok(run) = state.store.get_run(run_id).await else { return; };
    if run.status != lokiro_core::RunStatus::Running { return; }
    let Ok(steps) = state.store.list_run_steps(run_id).await else { return; };
    for step in steps {
        if step.status == TaskStatus::Ready {
            let _ = state.mark_step_deferred_if_in_flight(run_id, &step.task_id).await;
        }
    }
}

pub(super) fn advance_and_dispatch_run<'a>(state: &'a AppState, workspace_id: &'a str, run_id: &'a str) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
    Box::pin(async move {
        coalesced_advance_and_dispatch(state, run_id, true, Some(workspace_id.to_string()), "after merge/cleanup").await;
    })
}

pub(super) async fn handle_audit_event(state: &AppState, ev: AuditEvent) {
    match ev.event_type.as_str() {
        "task.handoff" | "run.step_completed" => {
            if let Some(ref rid) = ev.run_id {
                let is_decomposing = is_run_decomposing(&state.store, rid).await;
                let is_in_review = ev.payload.get("task_status").and_then(Value::as_str)
                    == Some("in_review");
                if is_in_review {
                    if !is_decomposing
                        && let Some(ref tid) = ev.task_id
                    { advance_run_for_in_review_task(state, &ev.workspace_id, rid, tid).await; }
                    // Dispatch any Ready tasks that were deferred by file leases just released on handoff.
                    coalesced_advance_and_dispatch(state, rid, false, None, "task.handoff_in_review").await;
                    return;
                }
                let defer_to_in_flight_worker = if let Some(ref tid) = ev.task_id {
                    state.in_flight_steps.lock().await.contains(&(rid.clone(), tid.clone()))
                } else { false };
                if defer_to_in_flight_worker { return; }
                let has_in_flight_merges = run_has_in_flight_merges(state, rid).await;
                // Do not let an in-flight merge on one branch block dispatching independent Ready branches.
                let should_advance = !is_decomposing && !has_in_flight_merges;
                coalesced_advance_and_dispatch(state, rid, should_advance, None, &ev.event_type).await;
            }
        }
        "task.updated" => {
            if ev.payload.get("status").and_then(Value::as_str) == Some("ready")
                && let Some(ref rid) = ev.run_id
            {
                let mode = run_dispatch_mode(&state.store, rid).await;
                if mode != RunDispatchMode::None
                    && let Some(ref tid) = ev.task_id
                {
                    let _ = state.mark_step_deferred_if_in_flight(rid, tid).await;
                }
                if mode != RunDispatchMode::None {
                    coalesced_advance_and_dispatch(state, rid, false, None, "task.updated").await;
                }
            }
        }
        "run.resumed" => {
            if let Some(ref rid) = ev.run_id {
                let mode = resolve_dispatch_mode_for_resume(state, rid).await;
                if mode != RunDispatchMode::None {
                    if let Some(ref tid) = ev.task_id {
                        let _ = state.mark_step_deferred_if_in_flight(rid, tid).await;
                    } else {
                        mark_ready_steps_deferred_if_in_flight(state, rid).await;
                    }
                    coalesced_advance_and_dispatch(state, rid, false, None, &ev.event_type).await;
                }
            }
        }
        "run.started" | "run.mode_changed" => {
            if let Some(ref rid) = ev.run_id
                && let Some(mode) = ev.payload.get("run_mode").and_then(Value::as_str)
            {
                let is_turbo = mode.eq_ignore_ascii_case("turbo");
                state.set_run_turbo_mode(rid, is_turbo).await;
                if is_turbo {
                    let state_c = state.clone();
                    let rid_c = rid.clone();
                    tokio::spawn(async move {
                        sweep_turbo_pending_approvals_for_run(&state_c, &rid_c).await;
                    });
                }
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
            if let Some(ref rid) = ev.run_id
                && let Some(approval_id) = ev.payload.get("approval_id").and_then(Value::as_str)
                && is_run_turbo_mode(state, &ev.workspace_id, rid).await
            {
                let state_c = state.clone();
                let aid = approval_id.to_string();
                tokio::spawn(async move {
                    review_and_settle_approval_turbo(&state_c, &aid).await;
                });
            }
        }
        "approval.resolved" => {
            if let Some(approval_id) = ev.payload.get("approval_id").and_then(Value::as_str) {
                let approved = ev.payload.get("status").and_then(Value::as_str).is_some_and(|s| s == "approved");
                let continue_with_supplement = ev.payload.get("action").and_then(Value::as_str).is_some_and(|s| s == "continue_with_supplement");
                if !continue_with_supplement {
                    let state_c = state.clone();
                    let aid = approval_id.to_string();
                    tokio::spawn(async move { handle_approval_resolved(&state_c, &aid, approved, false, false).await; });
                }
            }
        }
        "context.patch_resolved" => {
            let approved = ev.payload.get("approved").and_then(Value::as_bool).unwrap_or(false);
            if approved
                && let Some(proposal_id) = ev.payload.get("proposal_id").and_then(Value::as_str)
            { auto_apply_approved_proposal(state, proposal_id).await; }
        }
        "run.completed" => { if let Some(ref rid) = ev.run_id { cleanup_run_orchestrator_state(state, rid, false).await; } }
        "run.failed" | "run.cancelled" => { if let Some(ref rid) = ev.run_id { cleanup_run_orchestrator_state(state, rid, true).await; } }
        _ => {}
    }
}

pub(super) async fn handle_approval_resolved(state: &AppState, approval_id: &str, approved: bool, continue_with_supplement: bool, auto_redispatch: bool) {
    if !continue_with_supplement && !state.mark_approval_handled(approval_id).await { return; }

    // 1. Relay to any CodexAppServerAdapter waiting on a oneshot channel.
    state.relay_runtime_approval(approval_id, approved).await;

    let Ok(approval) = state.store.get_approval(approval_id).await else { return; };

    // 2. Ensure approved ContextPatch proposals are applied to Master Context.
    if approved
        && approval.kind == ApprovalKind::ContextPatch
        && let Some(proposal_id) = approval.payload.get("proposal_id").and_then(Value::as_str)
    { auto_apply_approved_proposal(state, proposal_id).await; }

    // 3. Complete any deferred Git worktree merge/cleanup and advance DAG dependencies on TaskCompletion.
    if approval.kind == ApprovalKind::TaskCompletion
        && let (Some(rid), Some(tid)) = (&approval.run_id, &approval.task_id)
    {
        if continue_with_supplement {
            if is_dialogue_escalation_approval(&approval) {
                reset_task_clarification_rounds(state, &approval.workspace_id, rid, tid).await;
            }
            // Ensure run transitions out of waiting_approval if needed before re-dispatching.
            let _ = state.store.advance_run(rid).await;
            let mut mode = run_dispatch_mode(&state.store, rid).await;
            if mode == RunDispatchMode::None && auto_redispatch {
                let _ = ensure_run_runtime_state(&state.store, rid, &approval.workspace_id, RunDispatchMode::Live).await;
                mode = RunDispatchMode::Live;
            }
            // Keep existing worktree & branch so re-dispatch continues from prior changes.
            if mode != RunDispatchMode::None {
                let _ = state.mark_step_deferred_if_in_flight(rid, tid).await;
                coalesced_advance_and_dispatch(state, rid, false, None, "approval.supplement").await;
            }
            return;
        }

        let pending = peek_pending_worktree_merge_item(&state.store, rid, tid).await;
        if let Some(merge_item) = pending {
            if approved {
                let task_title = state.store.get_task(tid).await.map(|t| t.title).unwrap_or_else(|_| tid.to_string());
                let worktree_exists = merge_item.worktree.worktree_path.exists();
                let has_commits = if worktree_exists {
                    let (_diff_opt, has_commits) = commit_worktree_and_check_ahead(state, &merge_item.worktree, &merge_item.target_branch, tid, &task_title).await;
                    has_commits
                } else { state.worktree_mgr.has_commits_ahead( &merge_item.worktree.repo_root, &merge_item.worktree.branch, &merge_item.target_branch, ).await };
                if worktree_exists && !has_commits { let _ = cleanup_worktree_only(state, &merge_item).await; } else {
                    match finalize_worktree_merge_or_resolve_conflict(state, &merge_item, approval.agent_id.as_deref(), Some(&approval), None).await
                    {
                        Ok(MergeFinalization::Escalated { .. }) => {
                            // Hold downstream unlocking until the escalated conflict override is resolved.
                            clear_approval_merge_pending(rid, tid).await;
                            return;
                        }
                        Ok(MergeFinalization::Merged { .. }) => {}
                        Err(err) => {
                            if !is_merge_already_in_flight_err(&err) {
                                let _ = persist_pending_worktree_merge(&state.store, &merge_item).await;
                                emit_worktree_merge_failed(state, &approval.workspace_id, &merge_item, approval.agent_id.as_deref(), &err.to_string()).await;
                            }
                            clear_approval_merge_pending(rid, tid).await;
                            tracing::warn!(run_id = %rid, task_id = %tid, error = %err, "deferred worktree merge failed");
                            return;
                        }
                    }
                }
            } else { let _ = cleanup_worktree_only(state, &merge_item).await; }
        }

        if approved { clear_approval_merge_pending(rid, tid).await; }

        // Advance DAG dependencies strictly AFTER deferred worktree merge/cleanup so parent tasks
        // see merged commits and rejected approvals transition the run out of waiting_approval cleanly.
        if !run_has_in_flight_merges(state, rid).await {
            if approved {
                coalesced_advance_and_dispatch(state, rid, true, Some(approval.workspace_id.clone()), "approval.approved").await;
            } else {
                let _ = state.store.advance_run(rid).await;
                state.reconcile_workspace_leases(&approval.workspace_id).await;
            }
        } else {
            state.reconcile_workspace_leases(&approval.workspace_id).await;
            coalesced_advance_and_dispatch(state, rid, false, Some(approval.workspace_id.clone()), "approval.resolved_while_merging").await;
        }
    } else if approval.kind == ApprovalKind::FileConflictOverride
        && let Some(conflict_id) = approval.payload.get("conflict_id").and_then(Value::as_str)
    {
        if approved || continue_with_supplement {
            // `retry_conflict_resolution` handles settling any remaining pending approvals for
            // `conflict_id`, advancing DAG dependencies, reconciling leases, and dispatching ready tasks once.
            if let Err(err) =
                retry_conflict_resolution(state, conflict_id, approval.decision_note.as_deref()).await
            {
                tracing::warn!(%conflict_id, error = %err, "retry_conflict_resolution on FileConflictOverride failed");
                if let Ok(rec) = state.store.get_worktree_merge_conflict(conflict_id).await {
                    let progress = resolve_parent_merge_progress(&state.store, &rec.workspace_id, &rec.run_id, &rec.incoming_task_id, false).await;
                    let _ = state.store.append_audit_event(
                            &rec.workspace_id, Some(&rec.run_id), Some(&rec.incoming_task_id), rec.incoming_agent_id.as_deref(), "worktree.merge_failed", "system",
                            json!({
                                "branch": rec.branch, "target_branch": rec.target_branch, "parent_task_id": progress.parent_task_id,
                                "merged_child_count": progress.merged_child_count, "total_child_count": progress.total_child_count, "error": err.to_string(),
                            }),
                        ).await;
                }
            }
        } else {
            let _ = state.store.update_worktree_merge_conflict_status(conflict_id, WorktreeConflictStatus::Failed, None, None, None, Some("Rejected by human director")).await;
            if let (Some(rid), Some(tid)) = (&approval.run_id, &approval.task_id)
                && let Some(merge_item) = take_pending_worktree_merge_item(&state.store, rid, tid).await
            { let _ = cleanup_worktree_only(state, &merge_item).await; }
        }
    }
}

pub(super) async fn auto_apply_approved_proposal(state: &AppState, proposal_id: &str) {
    let Ok(proposal) = state.store.get_context_proposal(proposal_id).await else { return; };
    if proposal.status != PatchStatus::Approved { return; }
    let reviewer = proposal.reviewed_by.as_deref().unwrap_or("orchestrator");
    if let Err(err) = state.store.apply_context_revision(&proposal.doc_id, proposal.base_version, &proposal.proposed_content, &proposal.diff_summary, reviewer, Some(&proposal.id)).await
    { tracing::warn!(%proposal_id, error = %err, "failed to auto-apply approved context patch"); }
}
