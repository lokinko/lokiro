use super::*;

pub(super) async fn dispatch_mock_run(state: &AppState, run_id: &str) -> LokiroResult<()> {
    let run = state.store.get_run(run_id).await?;
    if run.status != lokiro_core::RunStatus::Running { return Ok(()); }
    let exec_mode = resolve_run_execution_mode(state, &run.workspace_id, run_id).await;
    let is_sequential = exec_mode.is_sequential_single_window();
    if is_sequential
        && (is_run_decomposing(&state.store, run_id).await
            || run_has_merge_or_conflict_blockers(state, &run.workspace_id, run_id).await
            || run_has_pending_dialogue_escalation(state, &run.workspace_id, run_id).await)
    {
        return Ok(());
    }
    let (workspace, steps, channels) = (state.store.get_workspace(&run.workspace_id).await?, state.store.list_run_steps(run_id).await?, state.store.list_channels(&run.workspace_id, Some(run_id)).await?);
    if is_sequential && steps.iter().any(|s| matches!(s.status, TaskStatus::Claimed | TaskStatus::Running)) {
        state.mark_run_throttled(run_id).await;
        return Ok(());
    }
    let decomposing = state.store.get_active_decomposing_task_ids(run_id).await.unwrap_or_default();
    let ready_steps: Vec<_> = steps.into_iter().filter(|s| s.status == TaskStatus::Ready && !decomposing.contains(&s.task_id)).collect();
    if ready_steps.is_empty() { return Ok(()); }

    let workspace_tasks: HashMap<String, TaskNode> = state.store.list_tasks(&run.workspace_id, None).await.unwrap_or_default().into_iter().map(|t| (t.id.clone(), t)).collect();
    let mut candidates: Vec<(lokiro_core::RunStep, TaskNode)> = Vec::with_capacity(ready_steps.len());
    for step in ready_steps {
        if state.in_flight_steps.lock().await.contains(&(run_id.to_string(), step.task_id.clone())) { continue; }
        let task = match workspace_tasks.get(&step.task_id) {
            Some(t) => t.clone(),
            None => match state.store.get_task(&step.task_id).await { Ok(t) => t, Err(_) => continue },
        };
        candidates.push((step, task));
    }
    candidates.sort_by(|(_, a), (_, b)| compare_tasks_by_priority(a, b));
    let total_candidates = candidates.len();

    let (max_parallel, mut capacity_throttled) = (if is_sequential { 1 } else { state.max_parallel_steps.max(1) }, false);
    for (step, _task) in candidates {
        let key = (run_id.to_string(), step.task_id.clone());
        {
            let mut in_flight = state.in_flight_steps.lock().await;
            if is_sequential {
                if state.has_in_flight_step_for_run_or_workspace_locked(&in_flight, run_id, &run.workspace_id).await {
                    capacity_throttled = true;
                    break;
                }
            } else {
                let batch_extra = state.shared_batch_extra_steps.lock().await;
                if AppState::effective_in_flight_slot_count_locked(&in_flight, &batch_extra) >= max_parallel {
                    capacity_throttled = true;
                    break;
                }
            }
            if !in_flight.insert(key.clone()) { continue; }
        }
        state.register_in_flight_run_workspace(run_id, &run.workspace_id).await;
        if is_sequential && total_candidates > 1 {
            state.mark_run_throttled(run_id).await;
        }
        let (state_c, ws_c, plan_c, channels_c, run_id_c, tid_reg) = (state.clone(), workspace.clone(), run.compiled_plan.clone(), channels.clone(), run_id.to_string(), step.task_id.clone());
        let handle = tokio::spawn(async move {
            let res = execute_mock_step(&state_c, &ws_c.id, Path::new(&ws_c.root_path), &run_id_c, &plan_c, &channels_c, &step.id, &step.task_id).await;
            state_c.finish_in_flight_steps(std::slice::from_ref(&key)).await;
            if let Err(err) = res {
                let agent_id = format!("mock-{}-{}", short_id(&run_id_c), short_id(&step.task_id));
                handle_step_execution_error(&state_c, &ws_c.id, &run_id_c, &step.task_id, &agent_id, &err, "mock worker").await;
            }
        });
        state.register_in_flight_step_handle(run_id, &tid_reg, handle.abort_handle()).await;
        if is_sequential { break; }
    }
    if capacity_throttled { state.mark_run_throttled(run_id).await; }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn execute_mock_step(
    state: &AppState, workspace_id: &str, workspace_root: &Path, run_id: &str, compiled_plan: &CompiledPlan, channels: &[DiscussionChannel], step_id: &str, task_id: &str,
) -> LokiroResult<()> {
    let task = state.store.get_task(task_id).await?;
    let all_tasks = state.store.list_tasks(workspace_id, None).await.unwrap_or_default();
    let is_parent_rollup = is_parent_rollup_task(compiled_plan, &task, &all_tasks);
    let (step_phase, step_role) = if is_parent_rollup { ("optimizing", "parent_rollup") } else { ("executing", "leaf") };
    let child_task_ids = if is_parent_rollup { collect_rollup_child_task_ids(compiled_plan, &task, &all_tasks) } else { Vec::new() };
    let agent_id = format!("mock-{}-{}", short_id(run_id), short_id(task_id));
    let (working_dir, worktree_pair) = provision_step_worktree(state, workspace_id, workspace_root, run_id, &task, &agent_id).await?;

    let callbacks = Arc::new(StoreMockCallbacks {
        state: state.clone(), workspace_id: workspace_id.into(), run_id: run_id.into(), task: task.clone(),
        agent_name: format!("Mock Worker ({})", task.title), compiled_plan: compiled_plan.clone(), channels: channels.to_vec(), worktree: worktree_pair,
    });
    let config = MockAgentConfig { step_delay: Duration::from_millis(10), file_write: None, discussion_message: None, handoff_summary: None, simulate_failure: task.metadata.get("mock_simulate_failure").and_then(Value::as_str).map(ToString::to_string) };
    let adapter = MockAgentAdapter::new(config).with_callbacks(callbacks);
    let (events_tx, mut events_rx) = mpsc::channel(64);
    let (store_ev, ws_ev, run_ev, task_ev, agent_ev) = (state.store.clone(), workspace_id.to_string(), run_id.to_string(), task_id.to_string(), agent_id.clone());
    let events_handle = tokio::spawn(async move {
        while let Some(evt) = events_rx.recv().await {
            if let AdapterEvent::Progress { percent: Some(pct), message, .. } = evt && (25..100).contains(&pct) {
                let _ = store_ev.report_task_progress(&ws_ev, Some(&run_ev), &task_ev, &agent_ev, Some(pct), &message).await;
            }
        }
    });

    let task_model = clean_non_empty_str(task.metadata.get("model").and_then(Value::as_str));
    let task_effort = task.metadata.get("effort").and_then(Value::as_str).and_then(|s| s.parse::<ReasoningEffort>().ok());
    let prompt = format!("Execute task '{}': {}", task.title, task.description);
    let mut dispatch_payload = json!({
        "provider": AgentProvider::Mock, "transport": AgentTransport::InProcess, "agent_id": agent_id, "phase": step_phase, "step_role": step_role,
        "child_task_ids": child_task_ids, "workspace_id": workspace_id, "workspace_root": crate::workspace_path::normalize_workspace_root_path(&workspace_root.to_string_lossy()),
    });
    if let Some(ref m) = task_model && let Some(obj) = dispatch_payload.as_object_mut() {
        for k in ["model", "requested_model", "effective_model"] { obj.insert(k.into(), json!(m)); }
    }
    let _ = state.store.append_audit_event(workspace_id, Some(run_id), Some(task_id), Some(&agent_id), "orchestrator.step_dispatched", "system", dispatch_payload).await;

    let mut mock_meta = task.metadata.clone();
    let resolved_ws_root = enrich_workspace_exec_metadata(state, &mut mock_meta, workspace_id, workspace_root).await;
    let ctx = ExecutionContext {
        workspace_id: workspace_id.into(), run_id: Some(run_id.into()), step_id: step_id.into(), agent_id: agent_id.clone(), task: task.clone(),
        workspace_root: resolved_ws_root, working_dir, mcp_server_url: Some(format!("http://127.0.0.1:{}/mcp", state.http_port)), prompt: prompt.clone(),
        system_prompt: None, session_continuation: None, cache_key: Some(format!("lokiro:{workspace_id}:{task_id}")), conversation_history: Vec::new(),
        model: task_model.clone(), effort: task_effort, approval_handler: None, metadata: mock_meta,
    };

    let exec_res = adapter.execute(ctx, events_tx).await;
    let _ = events_handle.await;
    match &exec_res {
        Ok(outcome) => record_step_usage(state, workspace_id, Some(run_id), Some(task_id), Some(step_id), Some(&agent_id), AgentProvider::Mock, AgentTransport::InProcess, task_model.as_deref(), step_phase, &prompt, outcome).await,
        Err(_) if !matches!(state.store.get_task(task_id).await.ok().map(|t| t.status), Some(TaskStatus::InReview | TaskStatus::Done)) => {
            if let Some(item) = take_pending_worktree_merge_item(&state.store, run_id, task_id).await { let _ = checkpoint_or_cleanup_worktree(state, &item, &task.title, "mock_step_failed").await; }
        }
        Err(_) => {}
    }
    exec_res.map(|_| ())
}

struct StoreMockCallbacks {
    state: AppState, workspace_id: String, run_id: String, task: TaskNode, agent_name: String,
    compiled_plan: CompiledPlan, channels: Vec<DiscussionChannel>, worktree: Option<(WorktreeInfo, String)>,
}

impl MockRuntimeCallbacks for StoreMockCallbacks {
    fn on_register(&self, workspace_id: &str, agent_id: &str) -> BoxFuture<'_, LokiroResult<()>> {
        let (store, ws_id, aid, name, meta) = (self.state.store.clone(), workspace_id.to_string(), agent_id.to_string(), self.agent_name.clone(), self.task.metadata.clone());
        Box::pin(async move {
            let mut metadata = json!({ "mock": true });
            let (m, e) = (clean_non_empty_str(meta.get("model").and_then(Value::as_str)), meta.get("effort").and_then(Value::as_str).and_then(|s| s.parse::<ReasoningEffort>().ok()));
            if m.is_some() || e.is_some() { metadata = with_telemetry_fields(metadata, &resolve_model_telemetry(AgentProvider::Mock, AgentTransport::InProcess, m, e), None); }
            store.register_agent(new_agent_info(aid, &ws_id, name, AgentProvider::Mock, AgentTransport::InProcess, vec!["mock".into(), "code".into()], metadata)).await?;
            Ok(())
        })
    }

    fn on_claim(&self, task_id: &str, agent_id: &str) -> BoxFuture<'_, LokiroResult<()>> {
        let (state, ws_id, rid, tid, aid) = (self.state.clone(), self.workspace_id.clone(), self.run_id.clone(), task_id.to_string(), agent_id.to_string());
        Box::pin(async move { state.track_leases(&state.store.claim_task_atomic(&ws_id, Some(&rid), &tid, &aid, Some(300)).await?.leases); Ok(()) })
    }

    fn on_peer_discover(&self, task_id: &str, _agent_id: &str) -> BoxFuture<'_, LokiroResult<Vec<String>>> {
        let peers = allowed_peers(&self.compiled_plan, task_id);
        Box::pin(async move { Ok(peers) })
    }

    fn on_discussion_post(&self, task_id: &str, agent_id: &str, message: &str) -> BoxFuture<'_, LokiroResult<()>> {
        let allowed = allowed_channels(&self.compiled_plan, task_id);
        let channel_id = self.channels.iter().find(|ch| allowed.contains(&ch.name) && (ch.participant_task_ids.is_empty() || ch.participant_task_ids.iter().any(|id| id == task_id))).map(|ch| ch.id.clone());
        let (store, tid, aid, name, msg) = (self.state.store.clone(), task_id.to_string(), agent_id.to_string(), self.agent_name.clone(), message.to_string());
        Box::pin(async move {
            let Some(cid) = channel_id else { return Ok(()); };
            match store.post_discussion_message(&cid, &aid, &name, SenderType::Agent, Some(&tid), &msg, None).await { Ok(_) | Err(LokiroError::PolicyViolation(_)) => Ok(()), Err(e) => Err(e) }
        })
    }

    fn on_handoff(&self, task_id: &str, agent_id: &str, summary: &str) -> BoxFuture<'_, LokiroResult<()>> {
        let (state, ws_id, run_id, task, worktree) = (self.state.clone(), self.workspace_id.clone(), self.run_id.clone(), self.task.clone(), self.worktree.clone());
        let (task_id, agent_id, summary) = (task_id.to_string(), agent_id.to_string(), summary.to_string());
        Box::pin(async move {
            if let Some(spec) = task.metadata.get("mock_propose_context_patch") { maybe_propose_mock_context_patch(&state, &ws_id, &task_id, &agent_id, spec).await?; }
            let (mut diff_summary, mut has_commit) = (None, false);
            if let Some((ref wt, ref tb)) = worktree {
                let cap = state.worktree_mgr.capture_diff_summary(&wt.worktree_path).await?;
                if !cap.stat.trim().is_empty() { diff_summary = Some(cap.stat); } else if !cap.changed_files.is_empty() { diff_summary = Some(format!("changed: {}", cap.changed_files.join(", "))); }
                let msg = format!("lokiro({}): {}", short_id(&run_id), task.title);
                has_commit = state.worktree_mgr.commit_worktree_changes(&wt.worktree_path, &msg).await?.is_some() || state.worktree_mgr.has_commits_ahead(&wt.repo_root, &wt.branch, tb).await;
            }
            // Register pending worktree merge BEFORE submit_task_handoff; clear stale empty entry when !has_commit.
            let pre_reg = worktree.map(|(wt, tb)| PendingWorktreeMerge { worktree: wt, target_branch: tb, run_id: run_id.clone(), task_id: task_id.clone() });
            if has_commit && let Some(ref item) = pre_reg { let _ = persist_pending_worktree_merge(&state.store, item).await; }
            else if !has_commit && pre_reg.is_some() { let _ = take_pending_worktree_merge_item(&state.store, &run_id, &task_id).await; }
            let handoff = match state.store.submit_task_handoff(&ws_id, Some(&run_id), &task_id, &agent_id, &summary, diff_summary.as_deref(), false).await {
                Ok(h) => h,
                Err(err) => { if pre_reg.is_some() { let _ = take_pending_worktree_merge_item(&state.store, &run_id, &task_id).await; } return Err(err); }
            };
            let _ = state.lease_mgr.release_for_task(&task_id);
            state.reconcile_workspace_leases(&ws_id).await;

            if handoff.task_status == TaskStatus::InReview {
                if !has_commit && let Some(item) = take_pending_worktree_merge_item(&state.store, &run_id, &task_id).await.or(pre_reg) { let _ = cleanup_worktree_only(&state, &item).await; }
                advance_run_for_in_review_task(&state, &ws_id, &run_id, &task_id).await;
            } else if handoff.task_status == TaskStatus::Done {
                if let Some(item) = take_pending_worktree_merge_item(&state.store, &run_id, &task_id).await.or(pre_reg) {
                    if has_commit {
                        if matches!(finalize_pending_merge_checked(&state, &ws_id, &item, Some(&agent_id), None, None, None).await?, MergeFinalization::Merged { .. }) { advance_and_dispatch_run(&state, &ws_id, &run_id).await; }
                    } else { cleanup_worktree_only(&state, &item).await?; advance_and_dispatch_run(&state, &ws_id, &run_id).await; }
                } else { advance_and_dispatch_run(&state, &ws_id, &run_id).await; }
            }
            Ok(())
        })
    }
}

async fn maybe_propose_mock_context_patch(state: &AppState, workspace_id: &str, task_id: &str, agent_id: &str, spec: &Value) -> LokiroResult<()> {
    let doc = if let Some(id) = spec.get("doc_id").and_then(Value::as_str) { state.store.get_context_doc(id).await? }
    else if let Some(slug) = spec.get("slug").and_then(Value::as_str) { state.store.get_context_doc_by_slug(workspace_id, slug).await? }
    else { return Ok(()); };
    let proposed = spec.get("proposed_content").and_then(Value::as_str).unwrap_or(&doc.content);
    let diff = spec.get("diff_summary").and_then(Value::as_str).unwrap_or("Mock agent proposed context update");
    let rationale = spec.get("rationale").and_then(Value::as_str).unwrap_or("Update Master Context with task deliverable summary");
    state.store.propose_context_patch(workspace_id, &doc.id, doc.version, proposed, diff, rationale, Some(agent_id), Some(task_id)).await?;
    Ok(())
}
