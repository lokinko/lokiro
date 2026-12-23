use super::*;

pub(super) async fn dispatch_mock_run(state: &AppState, run_id: &str) -> LokiroResult<()> {
    let run = state.store.get_run(run_id).await?;
    if run.status != lokiro_core::RunStatus::Running { return Ok(()); }

    let exec_mode = resolve_run_execution_mode(state, &run.workspace_id, run_id).await;
    let is_sequential = exec_mode.is_sequential_single_window();

    if is_sequential {
        if is_run_decomposing(&state.store, run_id).await
            || run_has_merge_or_conflict_blockers(state, &run.workspace_id, run_id).await
            || run_has_pending_dialogue_escalation(state, &run.workspace_id, run_id).await
        {
            return Ok(());
        }
    }

    let workspace = state.store.get_workspace(&run.workspace_id).await?;
    let steps = state.store.list_run_steps(run_id).await?;
    if is_sequential
        && steps.iter().any(|s| matches!(s.status, TaskStatus::Claimed | TaskStatus::Running))
    {
        state.mark_run_throttled(run_id).await;
        return Ok(());
    }
    let channels = state.store.list_channels(&run.workspace_id, Some(run_id)).await?;

    let decomposing_tasks_for_run = state.store.get_active_decomposing_task_ids(run_id).await.unwrap_or_default();

    let ready_steps: Vec<_> = steps
        .into_iter()
        .filter(|s| s.status == TaskStatus::Ready && !decomposing_tasks_for_run.contains(&s.task_id))
        .collect();
    if ready_steps.is_empty() { return Ok(()); }

    let workspace_tasks: HashMap<String, TaskNode> = state
        .store
        .list_tasks(&run.workspace_id, None)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|t| (t.id.clone(), t))
        .collect();

    let mut candidates: Vec<(lokiro_core::RunStep, TaskNode)> = Vec::with_capacity(ready_steps.len());
    for step in ready_steps {
        let key = (run_id.to_string(), step.task_id.clone());
        if state.in_flight_steps.lock().await.contains(&key) { continue; }
        let task = match workspace_tasks.get(&step.task_id) {
            Some(t) => t.clone(),
            None => match state.store.get_task(&step.task_id).await {
                Ok(t) => t,
                Err(_) => continue,
            },
        };
        candidates.push((step, task));
    }

    candidates.sort_by(|(_, a), (_, b)| compare_tasks_by_priority(a, b));
    let total_candidates = candidates.len();

    let max_parallel = if is_sequential { 1 } else { state.max_parallel_steps.max(1) };

    for (step, _task) in candidates {
        let key = (run_id.to_string(), step.task_id.clone());
        {
            let mut in_flight = state.in_flight_steps.lock().await;
            if is_sequential {
                if state
                    .has_in_flight_step_for_run_or_workspace_locked(&in_flight, run_id, &run.workspace_id)
                    .await
                {
                    state.throttled_dispatch_runs.lock().await.insert(run_id.to_string());
                    break;
                }
            } else {
                let batch_extra = state.shared_batch_extra_steps.lock().await;
                let occupied = AppState::effective_in_flight_slot_count_locked(&in_flight, &batch_extra);
                if occupied >= max_parallel {
                    state.throttled_dispatch_runs.lock().await.insert(run_id.to_string());
                    break;
                }
            }
            if !in_flight.insert(key.clone()) { continue; }
        }
        state.register_in_flight_run_workspace(run_id, &run.workspace_id).await;
        if is_sequential && total_candidates > 1 {
            state.mark_run_throttled(run_id).await;
        }

        let state_cloned = state.clone();
        let workspace_cloned = workspace.clone();
        let plan_cloned = run.compiled_plan.clone();
        let channels_cloned = channels.clone();
        let run_id_owned = run_id.to_string();

        let task_id_for_register = step.task_id.clone();
        let handle = tokio::spawn(async move {
            let res = execute_mock_step(&state_cloned, &workspace_cloned.id, Path::new(&workspace_cloned.root_path), &run_id_owned, &plan_cloned, &channels_cloned, &step.id, &step.task_id).await;

            state_cloned.finish_in_flight_steps(std::slice::from_ref(&key)).await;

            if let Err(err) = res {
                if matches!(err, LokiroError::LeaseDenied(_) | LokiroError::Conflict(_)) {
                    tracing::debug!(run_id = %run_id_owned, task_id = %step.task_id, error = %err, "mock worker deferred by transient lease/claim contention");
                } else {
                    tracing::warn!(run_id = %run_id_owned, task_id = %step.task_id, error = %err, "mock worker step execution failed");
                }
                let agent_id = format!("mock-{}-{}", short_id(&run_id_owned), short_id(&step.task_id));
                handle_worker_step_error(&state_cloned, &workspace_cloned.id, &run_id_owned, &step.task_id, &agent_id, &err).await;
            }
        });
        state.register_in_flight_step_handle(run_id, &task_id_for_register, handle.abort_handle()).await;
        if is_sequential {
            break;
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn execute_mock_step(
    state: &AppState, workspace_id: &str, workspace_root: &Path, run_id: &str, compiled_plan: &CompiledPlan, channels: &[DiscussionChannel], step_id: &str, task_id: &str,
) -> LokiroResult<()> {
    let task = state.store.get_task(task_id).await?;
    let all_tasks = state.store.list_tasks(workspace_id, None).await.unwrap_or_default();
    let is_parent_rollup = is_parent_rollup_task(compiled_plan, &task, &all_tasks);
    let step_phase: &'static str = if is_parent_rollup { "optimizing" } else { "executing" };
    let step_role: &'static str = if is_parent_rollup { "parent_rollup" } else { "leaf" };
    let child_task_ids = if is_parent_rollup { collect_rollup_child_task_ids(compiled_plan, &task, &all_tasks) } else { Vec::new() };

    let agent_id = format!("mock-{}-{}", short_id(run_id), short_id(task_id));
    let agent_name = format!("Mock Worker ({})", task.title);

    let (working_dir, worktree_pair) = provision_step_worktree(state, workspace_id, workspace_root, run_id, &task, &agent_id).await?;

    let callbacks = Arc::new(StoreMockCallbacks {
        state: state.clone(), workspace_id: workspace_id.to_string(), run_id: run_id.to_string(), task: task.clone(), agent_name: agent_name.clone(), compiled_plan: compiled_plan.clone(), channels: channels.to_vec(), worktree: worktree_pair,
    });

    let config = MockAgentConfig { step_delay: Duration::from_millis(10), file_write: None, discussion_message: None, handoff_summary: None, simulate_failure: task.metadata.get("mock_simulate_failure").and_then(Value::as_str).map(ToString::to_string) };

    let adapter = MockAgentAdapter::new(config).with_callbacks(callbacks);
    let (events_tx, mut events_rx) = mpsc::channel(64);

    let store_for_events = state.store.clone();
    let ws_id_owned = workspace_id.to_string();
    let run_id_owned = run_id.to_string();
    let task_id_owned = task_id.to_string();
    let agent_id_owned = agent_id.clone();

    let events_handle = tokio::spawn(async move {
        while let Some(evt) = events_rx.recv().await {
            if let AdapterEvent::Progress { percent: Some(pct), message, .. } = evt
                && (25..100).contains(&pct)
            {
                let _ = store_for_events.report_task_progress(&ws_id_owned, Some(&run_id_owned), &task_id_owned, &agent_id_owned, Some(pct), &message).await;
            }
        }
    });

    let task_model = task.metadata.get("model").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string);
    let task_effort = task.metadata.get("effort").and_then(|v| v.as_str()).and_then(|s| s.parse::<lokiro_core::ReasoningEffort>().ok());

    let prompt = format!("Execute task '{}': {}", task.title, task.description);
    let model_hint = task_model.clone();
    let agent_id_for_usage = agent_id.clone();

    let mut dispatch_payload = json!({
        "provider": AgentProvider::Mock, "transport": AgentTransport::InProcess, "agent_id": agent_id, "phase": step_phase, "step_role": step_role, "child_task_ids": child_task_ids, "workspace_id": workspace_id,
        "workspace_root": crate::workspace_path::normalize_workspace_root_path(&workspace_root.to_string_lossy()),
    });
    if let Some(ref m) = model_hint
        && let Some(obj) = dispatch_payload.as_object_mut()
    {
        obj.insert("model".to_string(), json!(m));
        obj.insert("requested_model".to_string(), json!(m));
        obj.insert("effective_model".to_string(), json!(m));
    }
    let _ = state.store.append_audit_event(workspace_id, Some(run_id), Some(task_id), Some(&agent_id), "orchestrator.step_dispatched", "system", dispatch_payload).await;

    let mut mock_meta = task.metadata.clone();
    let resolved_ws_root =
        enrich_workspace_exec_metadata(state, &mut mock_meta, workspace_id, workspace_root).await;
    let ctx = ExecutionContext {
        workspace_id: workspace_id.to_string(), run_id: Some(run_id.to_string()), step_id: step_id.to_string(), agent_id, task: task.clone(), workspace_root: resolved_ws_root,
        working_dir, mcp_server_url: Some(format!("http://127.0.0.1:{}/mcp", state.http_port)), prompt: prompt.clone(), system_prompt: None, session_continuation: None,
        cache_key: Some(format!("lokiro:{workspace_id}:{task_id}")), conversation_history: Vec::new(), model: task_model, effort: task_effort, approval_handler: None, metadata: mock_meta,
    };

    let exec_res = adapter.execute(ctx, events_tx).await;
    let _ = events_handle.await;
    if exec_res.is_err() {
        let task_status = state.store.get_task(task_id).await.ok().map(|t| t.status);
        if !matches!(task_status, Some(TaskStatus::InReview | TaskStatus::Done))
            && let Some(item) = take_pending_worktree_merge_item(&state.store, run_id, task_id).await
        { let _ = checkpoint_or_cleanup_worktree(state, &item, &task.title, "mock_step_failed").await; }
    }
    if let Ok(ref outcome) = exec_res {
        record_step_usage(state, workspace_id, Some(run_id), Some(task_id), Some(step_id), Some(&agent_id_for_usage), AgentProvider::Mock, AgentTransport::InProcess, model_hint.as_deref(), step_phase, &prompt, outcome).await;
    }
    exec_res.map(|_| ())
}

pub(super) struct StoreMockCallbacks {
    state: AppState, workspace_id: String, run_id: String, task: TaskNode, agent_name: String, compiled_plan: CompiledPlan, channels: Vec<DiscussionChannel>, worktree: Option<(lokiro_runtime::WorktreeInfo, String)>,
}

impl MockRuntimeCallbacks for StoreMockCallbacks {
    fn on_register(&self, workspace_id: &str, agent_id: &str) -> BoxFuture<'_, LokiroResult<()>> {
        let store = self.state.store.clone();
        let workspace_id = workspace_id.to_string();
        let agent_id = agent_id.to_string();
        let agent_name = self.agent_name.clone();
        let task_meta = self.task.metadata.clone();
        Box::pin(async move {
            let now = Utc::now();
            let mut metadata = json!({ "mock": true });
            let configured_model = clean_non_empty_str(task_meta.get("model").and_then(Value::as_str));
            let configured_effort = task_meta.get("effort").and_then(Value::as_str).and_then(|s| s.parse::<ReasoningEffort>().ok());
            if configured_model.is_some() || configured_effort.is_some() {
                let telemetry = resolve_model_telemetry(AgentProvider::Mock, AgentTransport::InProcess, configured_model, configured_effort);
                if let Some(obj) = metadata.as_object_mut() { telemetry.write_to_json_object(obj, None); }
            }
            store.register_agent(AgentInfo {
                    id: agent_id, workspace_id, name: agent_name, provider: AgentProvider::Mock, transport: AgentTransport::InProcess, status: AgentStatus::Idle,
                    capabilities: vec!["mock".to_string(), "code".to_string()], current_task_id: None, last_heartbeat_at: now, metadata, registered_at: now,
                }).await?;
            Ok(())
        })
    }

    fn on_claim(&self, task_id: &str, agent_id: &str) -> BoxFuture<'_, LokiroResult<()>> {
        let state = self.state.clone();
        let workspace_id = self.workspace_id.clone();
        let run_id = self.run_id.clone();
        let task_id = task_id.to_string();
        let agent_id = agent_id.to_string();
        Box::pin(async move {
            let claimed = state.store.claim_task_atomic(&workspace_id, Some(&run_id), &task_id, &agent_id, Some(300)).await?;
            state.track_leases(&claimed.leases);
            Ok(())
        })
    }

    fn on_peer_discover(&self, task_id: &str, _agent_id: &str) -> BoxFuture<'_, LokiroResult<Vec<String>>> {
        let peers = allowed_peers(&self.compiled_plan, task_id);
        Box::pin(async move { Ok(peers) })
    }

    fn on_discussion_post(&self, task_id: &str, agent_id: &str, message: &str) -> BoxFuture<'_, LokiroResult<()>> {
        let store = self.state.store.clone();
        let allowed = allowed_channels(&self.compiled_plan, task_id);
        let channel = self.channels.iter().find(|ch| { allowed.contains(&ch.name) && (ch.participant_task_ids.is_empty() || ch.participant_task_ids.iter().any(|id| id == task_id)) });
        let channel_id = channel.map(|ch| ch.id.clone());
        let task_id = task_id.to_string();
        let agent_id = agent_id.to_string();
        let agent_name = self.agent_name.clone();
        let message = message.to_string();

        Box::pin(async move {
            let Some(cid) = channel_id else { return Ok(()); };
            match store.post_discussion_message(&cid, &agent_id, &agent_name, SenderType::Agent, Some(&task_id), &message, None).await
            { Ok(_) => Ok(()), Err(LokiroError::PolicyViolation(_)) => Ok(()), Err(e) => Err(e) }
        })
    }

    fn on_handoff(&self, task_id: &str, agent_id: &str, summary: &str) -> BoxFuture<'_, LokiroResult<()>> {
        let state = self.state.clone();
        let workspace_id = self.workspace_id.clone();
        let run_id = self.run_id.clone();
        let task = self.task.clone();
        let worktree = self.worktree.clone();
        let task_id = task_id.to_string();
        let agent_id = agent_id.to_string();
        let summary = summary.to_string();

        Box::pin(async move {
            // Optional Master Context patch proposal declared in task metadata.
            if let Some(patch_spec) = task.metadata.get("mock_propose_context_patch") {
                maybe_propose_mock_context_patch(&state, &workspace_id, &task_id, &agent_id, patch_spec).await?;
            }

            let mut diff_summary: Option<String> = None;
            let mut has_commit = false;

            if let Some((ref wt_info, ref target_branch)) = worktree {
                let captured = state.worktree_mgr.capture_diff_summary(&wt_info.worktree_path).await?;
                if !captured.stat.trim().is_empty() { diff_summary = Some(captured.stat.clone()); } else if !captured.changed_files.is_empty() {
                    diff_summary = Some(format!("changed: {}", captured.changed_files.join(", ")));
                }
                let commit_msg = format!("lokiro({}): {}", short_id(&run_id), task.title);
                if state.worktree_mgr.commit_worktree_changes(&wt_info.worktree_path, &commit_msg).await?.is_some()
                    || state.worktree_mgr.has_commits_ahead(&wt_info.repo_root, &wt_info.branch, target_branch).await
                { has_commit = true; }
            }

            // Register pending worktree merge BEFORE submit_task_handoff so an immediate
            // human approval cannot race ahead of pending_worktree_merges registration.
            let pre_registered_merge = worktree.as_ref().map(|(wt_info, target_branch)| { PendingWorktreeMerge { worktree: wt_info.clone(), target_branch: target_branch.clone(), run_id: run_id.clone(), task_id: task_id.clone() } });
            if has_commit
                && let Some(ref merge_item) = pre_registered_merge
            {
                let _ = persist_pending_worktree_merge(&state.store, merge_item).await;
            } else if !has_commit && pre_registered_merge.is_some() {
                let _ = take_pending_worktree_merge_item(&state.store, &run_id, &task_id).await;
            }

            let handoff = match state.store.submit_task_handoff(&workspace_id, Some(&run_id), &task_id, &agent_id, &summary, diff_summary.as_deref(), false).await
            {
                Ok(h) => h,
                Err(err) => {
                    if pre_registered_merge.is_some() { let _ = take_pending_worktree_merge_item(&state.store, &run_id, &task_id).await; }
                    return Err(err);
                }
            };
            let _ = state.lease_mgr.release_for_task(&task_id);
            state.reconcile_workspace_leases(&workspace_id).await;

            if handoff.task_status == TaskStatus::InReview {
                if !has_commit
                    && let Some(merge_item) =
                        take_pending_worktree_merge_item(&state.store, &run_id, &task_id).await.or(pre_registered_merge)
                { let _ = cleanup_worktree_only(&state, &merge_item).await; }
                advance_run_for_in_review_task(&state, &workspace_id, &run_id, &task_id).await;
            } else if handoff.task_status == TaskStatus::Done {
                if let Some(merge_item) =
                    take_pending_worktree_merge_item(&state.store, &run_id, &task_id).await.or(pre_registered_merge)
                {
                    if has_commit {
                        match finalize_worktree_merge_or_resolve_conflict(&state, &merge_item, Some(&agent_id), None, None).await
                        {
                            Ok(MergeFinalization::Merged { .. }) => { advance_and_dispatch_run(&state, &workspace_id, &run_id).await; }
                            Ok(MergeFinalization::Escalated { .. }) => {
                                // Hold downstream unlocking until FileConflictOverride resolves.
                            }
                            Err(err) => {
                                if !is_merge_already_in_flight_err(&err) {
                                    let _ = persist_pending_worktree_merge(&state.store, &merge_item).await;
                                    emit_worktree_merge_failed(&state, &workspace_id, &merge_item, Some(&agent_id), &err.to_string()).await;
                                }
                                return Err(err);
                            }
                        }
                    } else {
                        cleanup_worktree_only(&state, &merge_item).await?;
                        advance_and_dispatch_run(&state, &workspace_id, &run_id).await;
                    }
                } else { advance_and_dispatch_run(&state, &workspace_id, &run_id).await; }
            }

            Ok(())
        })
    }
}

pub(super) async fn maybe_propose_mock_context_patch(state: &AppState, workspace_id: &str, task_id: &str, agent_id: &str, spec: &Value) -> LokiroResult<()> {
    let doc = if let Some(doc_id) = spec.get("doc_id").and_then(Value::as_str) {
        state.store.get_context_doc(doc_id).await?
    } else if let Some(slug) = spec.get("slug").and_then(Value::as_str) {
        state.store.get_context_doc_by_slug(workspace_id, slug).await?
    } else { return Ok(()); };

    let proposed_content = spec.get("proposed_content").and_then(Value::as_str).unwrap_or(&doc.content);
    let diff_summary = spec.get("diff_summary").and_then(Value::as_str).unwrap_or("Mock agent proposed context update");
    let rationale = spec.get("rationale").and_then(Value::as_str).unwrap_or("Update Master Context with task deliverable summary");

    state.store.propose_context_patch(workspace_id, &doc.id, doc.version, proposed_content, diff_summary, rationale, Some(agent_id), Some(task_id)).await?;

    Ok(())
}
