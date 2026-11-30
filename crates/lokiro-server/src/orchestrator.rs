//! Background orchestrator loop, lease TTL reaper, approval bridge relay, and mock worker dispatcher.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use uuid::Uuid;

use lokiro_core::{
    AgentInfo, AgentProvider, AgentStatus, AgentTransport, ApprovalKind, ApprovalRequest,
    ApprovalStatus, AuditEvent, CompiledPlan, DiscussionChannel, IsolationMode, LokiroError,
    LokiroResult, PatchStatus, SenderType, TaskNode, TaskStatus,
    policy::{allowed_channels, allowed_peers},
};
use lokiro_runtime::{
    AdapterEvent, ApprovalBridge, BoxFuture, ExecutionContext, MockAgentAdapter, MockAgentConfig,
    MockRuntimeCallbacks, RuntimeAdapter, short_id,
};

use crate::state::{AppState, OrchestratorCommand, PendingWorktreeMerge};

/// Default interval for sweeping expired file leases (15 seconds per Spec 03).
pub const LEASE_REAPER_INTERVAL: Duration = Duration::from_secs(15);

/// Spawns the background orchestrator loop listening to `store.subscribe_audit()`,
/// orchestrator commands, and the periodic lease TTL reaper.
pub fn spawn_orchestrator(
    state: AppState,
    mut cmd_rx: mpsc::Receiver<OrchestratorCommand>,
) -> JoinHandle<()> {
    let mut audit_rx = state.store.subscribe_audit();
    tokio::spawn(async move {
        let mut reaper = tokio::time::interval(LEASE_REAPER_INTERVAL);
        // Consume the immediate first tick so startup doesn't run a redundant sweep.
        reaper.tick().await;

        loop {
            tokio::select! {
                cmd = cmd_rx.recv() => {
                    match cmd {
                        Some(OrchestratorCommand::DispatchMock { run_id }) => {
                            if let Err(err) = dispatch_mock_workers(&state, &run_id).await {
                                tracing::warn!(%run_id, error = %err, "failed to dispatch mock workers");
                            }
                        }
                        Some(OrchestratorCommand::RunResumed { run_id }) => {
                            if state.mock_enabled_runs.read().await.contains(&run_id)
                                && let Err(err) = dispatch_mock_wave(&state, &run_id).await
                            {
                                tracing::warn!(%run_id, error = %err, "failed to dispatch resumed mock wave");
                            }
                        }
                        Some(OrchestratorCommand::RunCancelled { run_id }) => {
                            state.mock_enabled_runs.write().await.remove(&run_id);
                            if let Some(handle) = state.active_runs.write().await.remove(&run_id) {
                                handle.abort();
                            }
                        }
                        Some(OrchestratorCommand::ApprovalResolved { approval_id, approved }) => {
                            handle_approval_resolved(&state, &approval_id, approved).await;
                        }
                        None => break,
                    }
                }
                ev_res = audit_rx.recv() => {
                    match ev_res {
                        Ok(ev) => handle_audit_event(&state, ev).await,
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            tracing::debug!(skipped, "orchestrator audit subscriber lagged");
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
                _ = reaper.tick() => {
                    if let Err(err) = state.store.expire_stale_leases().await {
                        tracing::debug!(error = %err, "lease TTL reaper failed");
                    }
                    let _ = state.lease_mgr.sweep_expired(Utc::now());
                }
            }
        }
    })
}

/// Creates an [`ApprovalBridge`] whose incoming runtime approval prompts (e.g., from
/// `CodexAppServerAdapter`) are persisted in Lokiro's `approvals` table and resolved via
/// `AppState::pending_runtime_approvals` when `/api/v1/approvals/{id}/resolve` is called.
pub fn spawn_approval_bridge_relay(
    state: AppState,
    workspace_id: String,
    run_id: Option<String>,
    task_id: Option<String>,
    agent_id: Option<String>,
) -> ApprovalBridge {
    let (bridge, mut rx) = ApprovalBridge::channel(32);
    tokio::spawn(async move {
        while let Some(prompt) = rx.recv().await {
            let approval_id = Uuid::new_v4().to_string();
            let req = ApprovalRequest {
                id: approval_id.clone(),
                workspace_id: workspace_id.clone(),
                run_id: run_id.clone(),
                task_id: task_id.clone(),
                agent_id: agent_id.clone(),
                kind: prompt.request.kind,
                title: prompt.request.title,
                description: prompt.request.description,
                payload: json!({
                    "runtime_request_id": prompt.request.request_id,
                    "details": prompt.request.payload,
                }),
                status: ApprovalStatus::Pending,
                decided_by: None,
                decision_note: None,
                created_at: Utc::now(),
                decided_at: None,
            };

            state
                .register_runtime_approval(approval_id.clone(), prompt.responder)
                .await;

            if let Err(err) = state.store.create_approval(req).await {
                tracing::warn!(%approval_id, error = %err, "failed to persist runtime approval");
                state.relay_runtime_approval(&approval_id, false).await;
            }
        }
    });
    bridge
}

/// Enables mock worker execution for `run_id` and dispatches all ready tasks in the active wave.
pub async fn dispatch_mock_workers(state: &AppState, run_id: &str) -> LokiroResult<()> {
    let run = state.store.get_run(run_id).await?;
    if !matches!(
        run.status,
        lokiro_core::RunStatus::Running | lokiro_core::RunStatus::Pending
    ) {
        return Ok(());
    }

    state
        .mock_enabled_runs
        .write()
        .await
        .insert(run_id.to_string());
    dispatch_mock_wave(state, run_id).await
}

async fn handle_audit_event(state: &AppState, ev: AuditEvent) {
    match ev.event_type.as_str() {
        "task.handoff" | "run.step_completed" => {
            if let Some(ref rid) = ev.run_id {
                if let Err(err) = state.store.advance_run_waves(rid).await {
                    tracing::debug!(run_id = %rid, error = %err, "advance_run_waves on handoff");
                }
                if state.mock_enabled_runs.read().await.contains(rid)
                    && let Err(err) = dispatch_mock_wave(state, rid).await
                {
                    tracing::warn!(run_id = %rid, error = %err, "dispatch_mock_wave failed");
                }
            }
        }
        "run.wave_started" => {
            if let Some(ref rid) = ev.run_id
                && state.mock_enabled_runs.read().await.contains(rid)
                && let Err(err) = dispatch_mock_wave(state, rid).await
            {
                tracing::warn!(run_id = %rid, error = %err, "dispatch_mock_wave on wave_started failed");
            }
        }
        "approval.resolved" => {
            if let Some(approval_id) = ev.payload.get("approval_id").and_then(Value::as_str) {
                let approved = ev
                    .payload
                    .get("status")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s == "approved");
                handle_approval_resolved(state, approval_id, approved).await;
            }
        }
        "context.patch_resolved" => {
            let approved = ev
                .payload
                .get("approved")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if approved
                && let Some(proposal_id) = ev.payload.get("proposal_id").and_then(Value::as_str)
            {
                auto_apply_approved_proposal(state, proposal_id).await;
            }
        }
        "run.completed" | "run.failed" | "run.cancelled" => {
            if let Some(ref rid) = ev.run_id {
                state.mock_enabled_runs.write().await.remove(rid);
                state.active_runs.write().await.remove(rid);
            }
        }
        _ => {}
    }
}

async fn handle_approval_resolved(state: &AppState, approval_id: &str, approved: bool) {
    // 1. Relay to any CodexAppServerAdapter waiting on a oneshot channel.
    state.relay_runtime_approval(approval_id, approved).await;

    let Ok(approval) = state.store.get_approval(approval_id).await else {
        return;
    };

    // 2. Ensure approved ContextPatch proposals are applied to Master Context.
    if approved
        && approval.kind == ApprovalKind::ContextPatch
        && let Some(proposal_id) = approval.payload.get("proposal_id").and_then(Value::as_str)
    {
        auto_apply_approved_proposal(state, proposal_id).await;
    }

    // 3. Complete any deferred Git worktree merge/cleanup and advance waves on TaskCompletion.
    if approval.kind == ApprovalKind::TaskCompletion
        && let (Some(rid), Some(tid)) = (&approval.run_id, &approval.task_id)
    {
        let pending = state
            .pending_worktree_merges
            .lock()
            .await
            .remove(&(rid.clone(), tid.clone()));
        if let Some(merge_item) = pending
            && approved
            && let Err(err) = finalize_worktree_merge(state, &merge_item, Some(&approval)).await
        {
            tracing::warn!(run_id = %rid, task_id = %tid, error = %err, "deferred worktree merge failed");
        }

        if approved {
            let _ = state.store.advance_run_waves(rid).await;
            if state.mock_enabled_runs.read().await.contains(rid)
                && let Err(err) = dispatch_mock_wave(state, rid).await
            {
                tracing::warn!(run_id = %rid, error = %err, "dispatch_mock_wave after approval failed");
            }
        }
    }
}

async fn auto_apply_approved_proposal(state: &AppState, proposal_id: &str) {
    let Ok(proposal) = state.store.get_context_proposal(proposal_id).await else {
        return;
    };
    if proposal.status != PatchStatus::Approved {
        return;
    }
    let reviewer = proposal
        .reviewed_by
        .as_deref()
        .unwrap_or("orchestrator");
    if let Err(err) = state
        .store
        .apply_context_revision(
            &proposal.doc_id,
            proposal.base_version,
            &proposal.proposed_content,
            &proposal.diff_summary,
            reviewer,
            Some(&proposal.id),
        )
        .await
    {
        tracing::warn!(%proposal_id, error = %err, "failed to auto-apply approved context patch");
    }
}

async fn dispatch_mock_wave(state: &AppState, run_id: &str) -> LokiroResult<()> {
    let run = state.store.get_run(run_id).await?;
    if run.status != lokiro_core::RunStatus::Running {
        return Ok(());
    }

    let workspace = state.store.get_workspace(&run.workspace_id).await?;
    let steps = state.store.list_run_steps(run_id).await?;
    let channels = state
        .store
        .list_channels(&run.workspace_id, Some(run_id))
        .await?;

    let ready_steps: Vec<_> = steps
        .into_iter()
        .filter(|s| s.wave_index == run.current_wave && s.status == TaskStatus::Ready)
        .collect();

    for step in ready_steps {
        let key = (run_id.to_string(), step.task_id.clone());
        {
            let mut in_flight = state.in_flight_steps.lock().await;
            if !in_flight.insert(key.clone()) {
                continue;
            }
        }

        let state_cloned = state.clone();
        let workspace_cloned = workspace.clone();
        let plan_cloned = run.compiled_plan.clone();
        let channels_cloned = channels.clone();
        let run_id_owned = run_id.to_string();

        tokio::spawn(async move {
            let res = execute_mock_step(
                &state_cloned,
                &workspace_cloned.id,
                Path::new(&workspace_cloned.root_path),
                &run_id_owned,
                &plan_cloned,
                &channels_cloned,
                &step.id,
                &step.task_id,
                step.lane_index,
            )
            .await;

            state_cloned.in_flight_steps.lock().await.remove(&key);

            if let Err(err) = res {
                tracing::warn!(
                    run_id = %run_id_owned,
                    task_id = %step.task_id,
                    error = %err,
                    "mock worker step execution failed"
                );
                let agent_id = format!(
                    "mock-{}-{}",
                    short_id(&run_id_owned),
                    short_id(&step.task_id)
                );
                let _ = state_cloned
                    .store
                    .release_or_fail_task(
                        &workspace_cloned.id,
                        Some(&run_id_owned),
                        &step.task_id,
                        &agent_id,
                        true,
                        &err.to_string(),
                    )
                    .await;
            }
        });
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn execute_mock_step(
    state: &AppState,
    workspace_id: &str,
    workspace_root: &Path,
    run_id: &str,
    compiled_plan: &CompiledPlan,
    channels: &[DiscussionChannel],
    step_id: &str,
    task_id: &str,
    lane_index: usize,
) -> LokiroResult<()> {
    let task = state.store.get_task(task_id).await?;
    let agent_id = format!("mock-{}-{}", short_id(run_id), short_id(task_id));
    let agent_name = format!("Mock Worker ({} / lane {})", task.title, lane_index);

    let mut worktree_pair: Option<(lokiro_runtime::WorktreeInfo, String)> = None;
    let working_dir = if task.isolation_mode == IsolationMode::GitWorktree
        && is_git_repo_with_head(workspace_root).await
    {
        let lock = state.repo_lock(workspace_root.to_path_buf()).await;
        let _guard = lock.lock().await;
        let target_branch = current_git_branch(workspace_root)
            .await
            .unwrap_or_else(|| "main".to_string());
        let wt_info = state
            .worktree_mgr
            .create_worktree(workspace_root, run_id, task_id, None)
            .await?;
        state
            .store
            .update_run_step_worktree(run_id, task_id, &wt_info.worktree_path.to_string_lossy())
            .await?;
        let _ = state
            .store
            .append_audit_event(
                workspace_id,
                Some(run_id),
                Some(task_id),
                Some(&agent_id),
                "worktree.created",
                &format!("agent:{agent_id}"),
                json!({
                    "branch": wt_info.branch,
                    "worktree_path": wt_info.worktree_path.to_string_lossy(),
                }),
            )
            .await;
        let dir = wt_info.worktree_path.clone();
        worktree_pair = Some((wt_info, target_branch));
        dir
    } else {
        workspace_root.to_path_buf()
    };

    let callbacks = Arc::new(StoreMockCallbacks {
        state: state.clone(),
        workspace_id: workspace_id.to_string(),
        run_id: run_id.to_string(),
        task: task.clone(),
        agent_name: agent_name.clone(),
        compiled_plan: compiled_plan.clone(),
        channels: channels.to_vec(),
        worktree: worktree_pair,
    });

    let config = MockAgentConfig {
        step_delay: Duration::from_millis(10),
        file_write: None,
        discussion_message: None,
        handoff_summary: None,
        simulate_failure: task
            .metadata
            .get("mock_simulate_failure")
            .and_then(Value::as_str)
            .map(ToString::to_string),
    };

    let adapter = MockAgentAdapter::new(config).with_callbacks(callbacks);
    let (events_tx, mut events_rx) = mpsc::channel(64);

    let store_for_events = state.store.clone();
    let ws_id_owned = workspace_id.to_string();
    let run_id_owned = run_id.to_string();
    let task_id_owned = task_id.to_string();
    let agent_id_owned = agent_id.clone();

    let events_handle = tokio::spawn(async move {
        while let Some(evt) = events_rx.recv().await {
            if let AdapterEvent::Progress {
                percent: Some(pct),
                message,
                ..
            } = evt
                && (25..100).contains(&pct)
            {
                let _ = store_for_events
                    .report_task_progress(
                        &ws_id_owned,
                        Some(&run_id_owned),
                        &task_id_owned,
                        &agent_id_owned,
                        Some(pct),
                        &message,
                    )
                    .await;
            }
        }
    });

    let ctx = ExecutionContext {
        workspace_id: workspace_id.to_string(),
        run_id: Some(run_id.to_string()),
        step_id: step_id.to_string(),
        agent_id,
        task: task.clone(),
        workspace_root: workspace_root.to_path_buf(),
        working_dir,
        mcp_server_url: Some(format!("http://127.0.0.1:{}/mcp", state.http_port)),
        prompt: format!("Execute task '{}': {}", task.title, task.description),
        model: None,
        approval_handler: None,
        metadata: task.metadata.clone(),
    };

    let exec_res = adapter.execute(ctx, events_tx).await;
    let _ = events_handle.await;
    exec_res.map(|_| ())
}

struct StoreMockCallbacks {
    state: AppState,
    workspace_id: String,
    run_id: String,
    task: TaskNode,
    agent_name: String,
    compiled_plan: CompiledPlan,
    channels: Vec<DiscussionChannel>,
    worktree: Option<(lokiro_runtime::WorktreeInfo, String)>,
}

impl MockRuntimeCallbacks for StoreMockCallbacks {
    fn on_register(&self, workspace_id: &str, agent_id: &str) -> BoxFuture<'_, LokiroResult<()>> {
        let store = self.state.store.clone();
        let workspace_id = workspace_id.to_string();
        let agent_id = agent_id.to_string();
        let agent_name = self.agent_name.clone();
        Box::pin(async move {
            let now = Utc::now();
            store
                .register_agent(AgentInfo {
                    id: agent_id,
                    workspace_id,
                    name: agent_name,
                    provider: AgentProvider::Mock,
                    transport: AgentTransport::InProcess,
                    status: AgentStatus::Idle,
                    capabilities: vec!["mock".to_string(), "code".to_string()],
                    current_task_id: None,
                    last_heartbeat_at: now,
                    metadata: json!({ "mock": true }),
                    registered_at: now,
                })
                .await?;
            Ok(())
        })
    }

    fn on_claim(&self, task_id: &str, agent_id: &str) -> BoxFuture<'_, LokiroResult<()>> {
        let store = self.state.store.clone();
        let workspace_id = self.workspace_id.clone();
        let run_id = self.run_id.clone();
        let task_id = task_id.to_string();
        let agent_id = agent_id.to_string();
        Box::pin(async move {
            store
                .claim_task_atomic(&workspace_id, Some(&run_id), &task_id, &agent_id, Some(300))
                .await?;
            Ok(())
        })
    }

    fn on_peer_discover(
        &self,
        task_id: &str,
        _agent_id: &str,
    ) -> BoxFuture<'_, LokiroResult<Vec<String>>> {
        let peers = allowed_peers(&self.compiled_plan, task_id);
        Box::pin(async move { Ok(peers) })
    }

    fn on_discussion_post(
        &self,
        task_id: &str,
        agent_id: &str,
        message: &str,
    ) -> BoxFuture<'_, LokiroResult<()>> {
        let store = self.state.store.clone();
        let allowed = allowed_channels(&self.compiled_plan, task_id);
        let channel = self.channels.iter().find(|ch| {
            allowed.contains(&ch.name)
                && (ch.participant_task_ids.is_empty()
                    || ch.participant_task_ids.iter().any(|id| id == task_id))
        });
        let channel_id = channel.map(|ch| ch.id.clone());
        let task_id = task_id.to_string();
        let agent_id = agent_id.to_string();
        let agent_name = self.agent_name.clone();
        let message = message.to_string();

        Box::pin(async move {
            let Some(cid) = channel_id else {
                return Ok(());
            };
            match store
                .post_discussion_message(
                    &cid,
                    &agent_id,
                    &agent_name,
                    SenderType::Agent,
                    Some(&task_id),
                    &message,
                    None,
                )
                .await
            {
                Ok(_) => Ok(()),
                Err(LokiroError::PolicyViolation(_)) => Ok(()),
                Err(e) => Err(e),
            }
        })
    }

    fn on_handoff(
        &self,
        task_id: &str,
        agent_id: &str,
        summary: &str,
    ) -> BoxFuture<'_, LokiroResult<()>> {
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
                maybe_propose_mock_context_patch(
                    &state,
                    &workspace_id,
                    &task_id,
                    &agent_id,
                    patch_spec,
                )
                .await?;
            }

            let mut diff_summary: Option<String> = None;
            let mut has_commit = false;

            if let Some((ref wt_info, _)) = worktree {
                let captured = state
                    .worktree_mgr
                    .capture_diff_summary(&wt_info.worktree_path)
                    .await?;
                if !captured.stat.trim().is_empty() {
                    diff_summary = Some(captured.stat.clone());
                } else if !captured.changed_files.is_empty() {
                    diff_summary = Some(format!("changed: {}", captured.changed_files.join(", ")));
                }
                let commit_msg = format!("lokiro({}): {}", short_id(&run_id), task.title);
                if state
                    .worktree_mgr
                    .commit_worktree_changes(&wt_info.worktree_path, &commit_msg)
                    .await?
                    .is_some()
                {
                    has_commit = true;
                }
            }

            let handoff = state
                .store
                .submit_task_handoff(
                    &workspace_id,
                    Some(&run_id),
                    &task_id,
                    &agent_id,
                    &summary,
                    diff_summary.as_deref(),
                    false,
                )
                .await?;

            if let Some((wt_info, target_branch)) = worktree {
                let merge_item = PendingWorktreeMerge {
                    worktree: wt_info,
                    target_branch,
                    run_id: run_id.clone(),
                    task_id: task_id.clone(),
                };
                if handoff.task_status == TaskStatus::Done {
                    if has_commit {
                        finalize_worktree_merge(&state, &merge_item, None).await?;
                    } else {
                        cleanup_worktree_only(&state, &merge_item).await?;
                    }
                } else if handoff.task_status == TaskStatus::InReview {
                    state
                        .pending_worktree_merges
                        .lock()
                        .await
                        .insert((run_id, task_id), merge_item);
                }
            }

            Ok(())
        })
    }
}

async fn maybe_propose_mock_context_patch(
    state: &AppState,
    workspace_id: &str,
    task_id: &str,
    agent_id: &str,
    spec: &Value,
) -> LokiroResult<()> {
    let doc = if let Some(doc_id) = spec.get("doc_id").and_then(Value::as_str) {
        state.store.get_context_doc(doc_id).await?
    } else if let Some(slug) = spec.get("slug").and_then(Value::as_str) {
        state
            .store
            .get_context_doc_by_slug(workspace_id, slug)
            .await?
    } else {
        return Ok(());
    };

    let proposed_content = spec
        .get("proposed_content")
        .and_then(Value::as_str)
        .unwrap_or(&doc.content);
    let diff_summary = spec
        .get("diff_summary")
        .and_then(Value::as_str)
        .unwrap_or("Mock agent proposed context update");
    let rationale = spec
        .get("rationale")
        .and_then(Value::as_str)
        .unwrap_or("Update Master Context with task deliverable summary");

    state
        .store
        .propose_context_patch(
            workspace_id,
            &doc.id,
            doc.version,
            proposed_content,
            diff_summary,
            rationale,
            Some(agent_id),
            Some(task_id),
        )
        .await?;

    Ok(())
}

async fn finalize_worktree_merge(
    state: &AppState,
    item: &PendingWorktreeMerge,
    approval: Option<&ApprovalRequest>,
) -> LokiroResult<()> {
    let lock = state.repo_lock(item.worktree.repo_root.clone()).await;
    let _guard = lock.lock().await;

    let merge_sha = state
        .worktree_mgr
        .merge_worktree_to_base(
            &item.worktree.repo_root,
            &item.worktree.branch,
            &item.target_branch,
        )
        .await?;

    let ws_id = if let Some(app) = approval {
        app.workspace_id.clone()
    } else {
        state.store.get_run(&item.run_id).await?.workspace_id
    };

    let _ = state
        .store
        .append_audit_event(
            &ws_id,
            Some(&item.run_id),
            Some(&item.task_id),
            None,
            "worktree.merged",
            "system",
            json!({
                "branch": item.worktree.branch,
                "target_branch": item.target_branch,
                "merge_sha": merge_sha,
            }),
        )
        .await;

    state
        .worktree_mgr
        .cleanup_worktree(
            &item.worktree.repo_root,
            &item.worktree.worktree_path,
            Some(&item.worktree.branch),
        )
        .await?;

    let _ = state
        .store
        .append_audit_event(
            &ws_id,
            Some(&item.run_id),
            Some(&item.task_id),
            None,
            "worktree.removed",
            "system",
            json!({
                "branch": item.worktree.branch,
                "worktree_path": item.worktree.worktree_path.to_string_lossy(),
            }),
        )
        .await;

    Ok(())
}

async fn cleanup_worktree_only(
    state: &AppState,
    item: &PendingWorktreeMerge,
) -> LokiroResult<()> {
    let lock = state.repo_lock(item.worktree.repo_root.clone()).await;
    let _guard = lock.lock().await;

    state
        .worktree_mgr
        .cleanup_worktree(
            &item.worktree.repo_root,
            &item.worktree.worktree_path,
            Some(&item.worktree.branch),
        )
        .await?;

    let ws_id = state.store.get_run(&item.run_id).await?.workspace_id;
    let _ = state
        .store
        .append_audit_event(
            &ws_id,
            Some(&item.run_id),
            Some(&item.task_id),
            None,
            "worktree.removed",
            "system",
            json!({
                "branch": item.worktree.branch,
                "worktree_path": item.worktree.worktree_path.to_string_lossy(),
            }),
        )
        .await;

    Ok(())
}

async fn is_git_repo_with_head(dir: &Path) -> bool {
    if !dir.join(".git").exists() {
        return false;
    }
    Command::new("git")
        .args(["rev-parse", "--verify", "HEAD"])
        .current_dir(dir)
        .output()
        .await
        .map(|o| o.status.success())
        .unwrap_or(false)
}

async fn current_git_branch(dir: &Path) -> Option<String> {
    let out = Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(dir)
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if name.is_empty() || name == "HEAD" {
        None
    } else {
        Some(name)
    }
}
