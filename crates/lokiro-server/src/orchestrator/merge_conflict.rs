use super::*;

pub(super) const MAX_CONFLICT_RESOLUTION_ROUNDS: u32 = 2;
pub(super) const CONFLICT_TRANSCRIPT_MAX_MESSAGES: usize = 12;
pub(super) const CONFLICT_TRANSCRIPT_MAX_TOTAL_BYTES: usize = 12 * 1024;
pub(super) const CONFLICT_TRANSCRIPT_MAX_MSG_BYTES: usize = 2 * 1024;
pub(super) const CONFLICT_STEP_CONTEXT_MAX_BYTES: usize = 2 * 1024;
pub(super) const CONFLICT_TIMELINE_RUN_WINDOW: usize = 32;
pub(super) const CONFLICT_TIMELINE_WS_WINDOW: usize = 64;

pub(super) struct ConflictMemoryTrimGuard;

impl Drop for ConflictMemoryTrimGuard { fn drop(&mut self) { trim_process_memory(false); } }

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum MergeFinalization { Merged { merge_sha: String }, Escalated { conflict_id: String, approval_id: String } }

#[derive(Debug, Clone)]
pub(super) enum ConflictRoundOutcome { ReadyToMerge { summary: String }, RetryNeeded { reason: String }, Escalate { reason: String } }

pub(super) fn extract_task_agent_from_timeline(events: Vec<AuditEvent>, task_id: &str) -> Option<String> {
    for ev in events.into_iter().rev() {
        if ev.task_id.as_deref() == Some(task_id)
            && matches!(ev.event_type.as_str(), "task.handoff" | "orchestrator.step_dispatched" | "task.claimed")
            && let Some(aid) = ev.agent_id.filter(|s| !s.trim().is_empty())
        { return Some(aid); }
    }
    None
}

pub(super) async fn resolve_task_agent_id(store: &lokiro_store::Store, workspace_id: &str, run_id: &str, task_id: &str, hint: Option<&str>) -> Option<String> {
    if let Some(h) = hint.map(str::trim).filter(|s| !s.is_empty()) { return Some(h.to_string()); }
    if let Ok(steps) = store.list_run_steps(run_id).await
        && let Some(aid) = steps.into_iter().find(|s| s.task_id == task_id).and_then(|s| s.agent_id).filter(|s| !s.trim().is_empty())
    { return Some(aid); }
    if let Ok(task) = store.get_task(task_id).await
        && let Some(aid) = task.assigned_agent_id.filter(|s| !s.trim().is_empty())
    { return Some(aid); }
    if let Ok(events) = store.list_latest_timeline(workspace_id, Some(run_id), Some(0), None, Some(CONFLICT_TIMELINE_RUN_WINDOW)).await
        && let Some(aid) = extract_task_agent_from_timeline(events, task_id)
    { return Some(aid); }
    if let Ok(events) = store.list_latest_timeline(workspace_id, None, Some(0), None, Some(CONFLICT_TIMELINE_WS_WINDOW)).await
        && let Some(aid) = extract_task_agent_from_timeline(events, task_id)
    { return Some(aid); }
    None
}

pub(super) async fn match_merged_events_to_counterparty(
    store: &lokiro_store::Store, workspace_id: &str, run_id: &str, incoming_task_id: &str, target_commits: &HashSet<&str>, conflicted_paths: &[String], events: Vec<AuditEvent>,
) -> Option<(String, Option<String>, Option<String>)> {
    // `list_latest_timeline` returns ascending `seq`, so iterate in reverse for newest-first.
    for ev in events.into_iter().rev() {
        let Some(cp_task_id) = ev.task_id.as_deref().filter(|id| *id != incoming_task_id) else { continue; };
        let merge_sha = ev.payload.get("merge_sha").and_then(Value::as_str).map(str::to_string);
        let head_sha = ev.payload.get("head_sha").and_then(Value::as_str).map(str::to_string);
        let sha_match = merge_sha.as_deref().is_some_and(|s| target_commits.contains(s))
            || head_sha.as_deref().is_some_and(|s| target_commits.contains(s));
        let file_match = ev.payload.get("changed_files").and_then(Value::as_array).is_some_and(|arr| { arr.iter().filter_map(Value::as_str).any(|p| conflicted_paths.iter().any(|cp| cp == p)) });
        if sha_match || file_match {
            let cp_agent = ev.payload.get("agent_id").and_then(Value::as_str).map(str::to_string).or(ev.agent_id.clone());
            let resolved_agent =
                resolve_task_agent_id(store, workspace_id, run_id, cp_task_id, cp_agent.as_deref()).await;
            return Some((cp_task_id.to_string(), resolved_agent, merge_sha));
        }
    }
    None
}

pub(super) async fn identify_conflicting_counterparty(
    store: &lokiro_store::Store, workspace_id: &str, run_id: &str, incoming_task_id: &str, conflict: &MergeConflictDetails,
) -> Option<(String, Option<String>, Option<String>)> {
    let target_commits: HashSet<&str> = conflict.conflicted_files.iter().flat_map(|f| f.target_commits.iter().map(String::as_str)).collect();
    let conflicted_paths: Vec<String> = conflict.conflicted_files.iter().map(|f| f.path.clone()).collect();

    // Stage 1: Prefer most recent `worktree.merged` events within the same run.
    if let Ok(events) = store.list_latest_timeline(workspace_id, Some(run_id), Some(0), Some("worktree.merged"), Some(CONFLICT_TIMELINE_RUN_WINDOW)).await
        && let Some(found) = match_merged_events_to_counterparty(store, workspace_id, run_id, incoming_task_id, &target_commits, &conflicted_paths, events).await
    { return Some(found); }

    // Stage 2: Fall back to most recent workspace-wide `worktree.merged` events.
    if let Ok(events) = store.list_latest_timeline(workspace_id, None, Some(0), Some("worktree.merged"), Some(CONFLICT_TIMELINE_WS_WINDOW)).await
        && let Some(found) = match_merged_events_to_counterparty(store, workspace_id, run_id, incoming_task_id, &target_commits, &conflicted_paths, events).await
    { return Some(found); }

    // Fallback: match completed tasks in this run whose write_scope overlaps any conflicted file.
    if let Ok(steps) = store.list_run_steps(run_id).await {
        for step in steps {
            if step.task_id == incoming_task_id || step.status != TaskStatus::Done { continue; }
            if let Ok(t) = store.get_task(&step.task_id).await
                && !t.write_scope.is_empty()
                && scopes_overlap(&t.write_scope, &conflicted_paths)
            {
                let cp_agent = resolve_task_agent_id(store, workspace_id, run_id, &t.id, step.agent_id.as_deref()).await;
                return Some((t.id, cp_agent, None));
            }
        }
    }

    None
}

pub(super) fn build_conflict_channel_name(incoming_task_id: &str, counterparty_task_id: Option<&str>) -> String {
    match counterparty_task_id { Some(cp) => format!("conflict:{}+{}", short_id(incoming_task_id), short_id(cp)), None => format!("conflict:{}", short_id(incoming_task_id)) }
}

pub(super) async fn post_conflict_channel_msg(
    store: &lokiro_store::Store, channel_id: &str, sender_id: &str, sender_name: &str, sender_type: SenderType, task_id: Option<&str>, content: &str,
) {
    match store.post_discussion_message(channel_id, sender_id, sender_name, sender_type, task_id, content, None).await
    {
        Ok(_) => {}
        Err(LokiroError::PolicyViolation(_)) if sender_type == SenderType::Agent => {
            let _ = store.post_discussion_message(channel_id, sender_id, sender_name, SenderType::System, task_id, content, None).await;
        }
        Err(err) => { tracing::debug!(%channel_id, error = %err, "failed to post conflict channel message"); }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn emit_conflict_party_event(
    store: &lokiro_store::Store, workspace_id: &str, run_id: &str, conflict_id: &str, channel_id: &str, task_id: Option<&str>, parent_task_id: Option<&str>, agent_id: Option<&str>, role: &str, phase: &str, round: u32, summary: &str,
) {
    let actor = agent_id.map(|a| format!("agent:{a}")).unwrap_or_else(|| "system".to_string());
    let _ = store.append_audit_event(
            workspace_id, Some(run_id), task_id, agent_id, "worktree.conflict_party_responded", &actor,
            json!({ "conflict_id": conflict_id, "conflict_channel_id": channel_id, "parent_task_id": parent_task_id, "role": role, "phase": phase, "round": round, "summary": summary }),
        ).await;
}

pub(super) fn truncate_utf8_bytes(input: &str, max_bytes: usize) -> String {
    lokiro_core::truncate_utf8_bytes(input, max_bytes, "\n... [truncated]")
}

pub(super) fn format_bounded_conflict_transcript(messages: &[DiscussionMessage], max_messages: usize, max_total_bytes: usize, max_per_msg_bytes: usize) -> String {
    if messages.is_empty() || max_messages == 0 || max_total_bytes == 0 { return String::new(); }

    let start = messages.len().saturating_sub(max_messages);
    let tail = &messages[start..];

    let mut selected_rev: Vec<String> = Vec::with_capacity(tail.len());
    let mut used_bytes: usize = 0;

    for msg in tail.iter().rev() {
        let content = truncate_utf8_bytes(&msg.content, max_per_msg_bytes);
        let formatted = format!("- [{}]: {}", msg.sender_name, content);
        let sep_bytes = usize::from(!selected_rev.is_empty());

        if used_bytes + sep_bytes + formatted.len() <= max_total_bytes {
            used_bytes += sep_bytes + formatted.len();
            selected_rev.push(formatted);
        } else if selected_rev.is_empty() {
            // Always retain at least the newest message (safely clipped to total budget).
            selected_rev.push(truncate_utf8_bytes(&formatted, max_total_bytes));
            break;
        } else { break; }
    }

    selected_rev.reverse();
    selected_rev.join("\n")
}

pub(super) fn synthesize_counterparty_advisory_from_step(
    cp_task: &TaskNode, cp_agent: &str, conflicted_paths: &[String], handoff_summary: Option<&str>, diff_summary: Option<&str>, human_guidance: Option<&str>,
) -> Option<String> {
    let handoff = handoff_summary.map(str::trim).filter(|s| !s.is_empty());
    let diff = diff_summary.map(str::trim).filter(|s| !s.is_empty());
    if handoff.is_none() && diff.is_none() { return None; }

    let mut sections = vec![format!(
        "[Structured Preservation Constraints] Counterparty task `{}` ('{}', agent `{}`) already merged changes affecting [{}]. Preserve its contracts and edits when integrating.", cp_task.id, cp_task.title, cp_agent,
        conflicted_paths.join(", ")
    )];

    if let Some(h) = handoff { sections.push(format!("Handoff Summary:\n{}", truncate_utf8_bytes(h, CONFLICT_STEP_CONTEXT_MAX_BYTES))); }
    if let Some(d) = diff { sections.push(format!("Merged Diff Context:\n{}", truncate_utf8_bytes(d, CONFLICT_STEP_CONTEXT_MAX_BYTES))); }
    if let Some(g) = human_guidance.map(str::trim).filter(|s| !s.is_empty()) {
        sections.push(format!("Human Guidance:\n{}", truncate_utf8_bytes(g, CONFLICT_STEP_CONTEXT_MAX_BYTES)));
    }

    Some(sections.join("\n\n"))
}

pub(super) struct LiveConflictPartyContext { pub(super) binding: ResolvedLiveBinding, pub(super) session_id: Option<String>, pub(super) cache_key: Option<String> }

pub(super) async fn resolve_conflict_session_and_cache_key(
    state: &AppState, workspace_id: &str, run_id: &str, task: &TaskNode, binding: &ResolvedLiveBinding,
) -> (Option<String>, Option<String>) {
    let session_key = task.parent_task_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&task.id);
    let mut prior_session = load_workspace_shared_session(&state.store, workspace_id, Some(run_id), session_key).await;
    if prior_session.is_none() && session_key != task.id {
        prior_session = load_workspace_shared_session(&state.store, workspace_id, Some(run_id), &format!("task:{}", task.id)).await;
    }
    if prior_session.is_none() && session_key != task.id {
        prior_session = load_workspace_shared_session(&state.store, workspace_id, Some(run_id), &task.id).await;
    }

    let prefix_seed = prior_session
        .as_ref()
        .and_then(|s| s.prefix_sha256.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(session_key);
    let cache_key = Some(lokiro_core::derive_prompt_cache_key(workspace_id, prefix_seed));

    if !is_resumable_transport(binding.transport) || !shared_conversation_enabled(task) { return (None, cache_key); }

    if let Some(session) = prior_session
        && session.provider == binding.provider
        && is_resumable_transport(session.transport)
        && session.transport == binding.transport
        && !session.conversation_id.trim().is_empty()
    { return (Some(session.conversation_id), cache_key); }

    if let Some(meta_conv_id) = task.metadata.get("shared_conversation_id").or_else(|| task.metadata.get("parent_conversation_id")).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
    {
        let meta_provider_ok = task.metadata.get("shared_conversation_provider").and_then(Value::as_str).is_none_or(|p| p == binding.provider.as_str());
        let meta_transport_ok = task.metadata.get("shared_conversation_transport").and_then(Value::as_str).is_none_or(|t| t == binding.transport.as_str());
        if meta_provider_ok && meta_transport_ok { return (Some(meta_conv_id.to_string()), cache_key); }
    }

    (None, cache_key)
}

pub(super) fn resolve_conflict_markers_combined(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut lines = raw.lines().peekable();
    let mut saw_conflict = false;

    while let Some(line) = lines.next() {
        if line.starts_with("<<<<<<<") {
            saw_conflict = true;
            let mut ours = Vec::new();
            let mut theirs = Vec::new();
            let mut in_theirs = false;
            let mut closed = false;
            for inner in lines.by_ref() {
                if inner.starts_with("<<<<<<<") { return None; } else if inner.starts_with("=======") {
                    if in_theirs { return None; }
                    in_theirs = true;
                } else if inner.starts_with(">>>>>>>") {
                    if !in_theirs { return None; }
                    closed = true;
                    break;
                } else if in_theirs { theirs.push(inner); } else { ours.push(inner); }
            }
            if !closed { return None; }
            // Emit target_branch (theirs during worktree merge) first, then incoming (ours),
            // deduplicating only against the current conflict block's `theirs` in O(1).
            let mut theirs_set: HashSet<&str> = HashSet::with_capacity(theirs.len());
            for l in theirs { theirs_set.insert(l); out.push_str(l); out.push('\n'); }
            for l in ours { if l.trim().is_empty() || !theirs_set.contains(l) { out.push_str(l); out.push('\n'); } }
        } else if line.starts_with("=======") || line.starts_with(">>>>>>>") { return None; } else {
            out.push_str(line);
            out.push('\n');
        }
    }

    if !saw_conflict { return Some(raw.to_string()); }
    Some(out)
}

pub(super) fn parse_conflict_signoff_verdict(summary: &str) -> (bool, String) {
    let trimmed = summary.trim();
    if let Some(start) = trimmed.find('{') && let Some(end) = trimmed.rfind('}')
        && let Ok(val) = serde_json::from_str::<Value>(&trimmed[start..=end])
        && let Some(approved) = val.get("approved").and_then(Value::as_bool)
    { let feedback = val.get("feedback").and_then(Value::as_str).unwrap_or(trimmed).to_string(); return (approved, feedback); }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("\"approved\":false")
        || lower.contains("\"approved\": false")
        || lower.starts_with("reject")
        || lower.contains("not approved")
    { (false, trimmed.to_string()) } else { (true, trimmed.to_string()) }
}

pub(super) fn extract_outcome_conversation_id(outcome: &lokiro_runtime::ExecutionOutcome) -> Option<String> {
    let raw = outcome.raw_output.as_ref()?;
    clean_non_empty_str(raw.get("conversation_id").or_else(|| raw.get("thread_id")).or_else(|| raw.get("response_id")).and_then(Value::as_str))
}

pub(super) fn extract_outcome_preferred_text(outcome: &lokiro_runtime::ExecutionOutcome) -> &str {
    outcome.raw_output.as_ref().and_then(|v| v.get("assistant_text")).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).unwrap_or_else(|| outcome.summary.trim())
}

pub(super) const CONFLICT_SYSTEM_PROMPT: &str = "You are participating in Lokiro two-party Git worktree merge conflict resolution. Follow each phase's exact read-only or edit instructions, preserve both parties' invariants, and never run `git commit` or `git merge --abort`.";

#[allow(clippy::too_many_arguments)]
pub(super) async fn execute_conflict_turn(
    state: &AppState, adapter: &dyn RuntimeAdapter, workspace_id: &str, workspace_root: &Path, working_dir: &Path, run_id: &str, step_id: &str, agent_id: &str,
    task: &TaskNode, model: Option<String>, effort: Option<ReasoningEffort>, prompt: String, system_prompt: Option<String>, session_continuation: Option<SessionContinuation>,
    cache_key: Option<String>, conversation_history: Vec<ConversationTurn>, fallback_full_prompt: Option<String>,
) -> LokiroResult<(lokiro_runtime::ExecutionOutcome, Option<String>)> {
    let provider = adapter.provider();
    let transport = adapter.transport();
    let (events_tx, mut events_rx) = mpsc::channel(32);
    let store_c = state.store.clone();
    let ws_c = workspace_id.to_string();
    let rid_c = run_id.to_string();
    let tid_c = task.id.clone();
    let aid_c = agent_id.to_string();
    let step_c = step_id.to_string();
    let relay_handle = tokio::spawn(async move {
        let actor = format!("agent:{aid_c}");
        let mut cid: Option<String> = None;
        while let Some(evt) = events_rx.recv().await {
            match evt {
                AdapterEvent::Progress { percent, message, .. } => {
                    let _ = store_c.append_audit_event(&ws_c, Some(&rid_c), Some(&tid_c), Some(&aid_c), "task.progress", &actor, json!({ "phase": "conflict_resolution", "step_id": step_c, "percent": percent, "message": message })).await;
                }
                AdapterEvent::ConversationState { conversation_id, provider, model, run_state, summary, .. } => {
                    if !conversation_id.trim().is_empty() { cid = Some(conversation_id.clone()); }
                    let _ = store_c.append_audit_event(
                            &ws_c, Some(&rid_c), Some(&tid_c), Some(&aid_c), "task.conversation_state", &actor,
                            json!({ "phase": "conflict_resolution", "step_id": step_c, "conversation_id": conversation_id, "provider": provider, "model": model, "run_state": run_state, "summary": summary }),
                        ).await;
                }
                _ => {}
            }
        }
        cid
    });
    let mut conflict_meta = task.metadata.clone();
    let resolved_ws_root =
        enrich_workspace_exec_metadata(state, &mut conflict_meta, workspace_id, workspace_root).await;
    if let Some(ref fb) = fallback_full_prompt
        && let Some(obj) = conflict_meta.as_object_mut()
    { obj.insert("fallback_full_prompt".to_string(), json!(fb)); }
    let prompt_for_usage = match system_prompt.as_deref() { Some(sys) if !sys.trim().is_empty() && !prompt.starts_with(sys) => { format!("{sys}\n\n{prompt}") } _ => prompt.clone() };
    let model_hint = model.clone();
    let ctx = ExecutionContext {
        workspace_id: workspace_id.to_string(), run_id: Some(run_id.to_string()), step_id: step_id.to_string(), agent_id: agent_id.to_string(), task: task.clone(),
        workspace_root: resolved_ws_root, working_dir: working_dir.to_path_buf(), mcp_server_url: Some(format!("http://127.0.0.1:{}/mcp", state.http_port)), prompt,
        system_prompt, session_continuation, cache_key: cache_key.or_else(|| Some(format!("lokiro:{workspace_id}:conflict:{}", task.id))), conversation_history, model, effort, approval_handler: None, metadata: conflict_meta,
    };
    let outcome = adapter.execute(ctx, events_tx).await?;
    let event_cid = relay_handle.await.ok().flatten();
    let final_cid = event_cid.or_else(|| extract_outcome_conversation_id(&outcome));
    record_step_usage(state, workspace_id, Some(run_id), Some(&task.id), Some(step_id), Some(agent_id), provider, transport, model_hint.as_deref(), "conflict_resolution", &prompt_for_usage, &outcome).await;
    Ok((outcome, final_cid))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_mock_joint_conflict_resolution(
    state: &AppState, ws_id: &str, item: &PendingWorktreeMerge, conflict_id: &str, channel_id: &str, incoming_task: &TaskNode, incoming_agent_id: &str,
    counterparty_task: Option<&TaskNode>, counterparty_agent_id: Option<&str>, conflicted_paths: &[String], round: u32, human_guidance: Option<&str>,
) -> LokiroResult<ConflictRoundOutcome> {
    if let (Some(cp_task), Some(cp_agent)) = (counterparty_task, counterparty_agent_id) {
        let proposal = format!(
            "[Round {round} Proposal] Counterparty task '{}' ({}) requires preserving its merged edits in [{}].{}", cp_task.title, cp_agent, conflicted_paths.join(", "),
            human_guidance.map(|g| format!(" Human guidance: {g}")).unwrap_or_default()
        );
        post_conflict_channel_msg(&state.store, channel_id, cp_agent, cp_agent, SenderType::Agent, Some(&cp_task.id), &proposal).await;
        emit_conflict_party_event(&state.store, ws_id, &item.run_id, conflict_id, channel_id, Some(&cp_task.id), incoming_task.parent_task_id.as_deref(), Some(cp_agent), "counterparty", "proposal", round, &proposal).await;
    }

    if incoming_task.metadata.get("mock_conflict_fail").and_then(Value::as_bool)
        == Some(true)
    {
        let reason = "Incoming mock worker simulated unresolvable conflict (mock_conflict_fail=true)".to_string();
        post_conflict_channel_msg(&state.store, channel_id, incoming_agent_id, incoming_agent_id, SenderType::Agent, Some(&incoming_task.id), &reason).await;
        emit_conflict_party_event(&state.store, ws_id, &item.run_id, conflict_id, channel_id, Some(&incoming_task.id), incoming_task.parent_task_id.as_deref(), Some(incoming_agent_id), "incoming", "resolution", round, &reason).await;
        return Ok(ConflictRoundOutcome::Escalate { reason });
    }

    for rel in conflicted_paths {
        let full = item.worktree.worktree_path.join(rel);
        let raw = tokio::fs::read_to_string(&full).await.map_err(|e| { LokiroError::Runtime(format!("failed to read conflicted file {}: {e}", full.display())) })?;
        // `resolve_conflict_markers_combined` guarantees zero conflict markers in `resolved`,
        // avoiding a redundant full-file re-read after writing to disk.
        let Some(resolved) = resolve_conflict_markers_combined(&raw) else {
            return Ok(ConflictRoundOutcome::RetryNeeded { reason: format!("malformed conflict markers in {rel}"), });
        };
        tokio::fs::write(&full, resolved).await.map_err(|e| { LokiroError::Runtime(format!("failed to write resolved file {}: {e}", full.display())) })?;
    }

    let resolution_note = format!("[Round {round} Resolution] Incoming task '{}' ({}) combined both parties' edits in [{}] with zero conflict markers.", incoming_task.title, incoming_agent_id, conflicted_paths.join(", "));
    post_conflict_channel_msg(&state.store, channel_id, incoming_agent_id, incoming_agent_id, SenderType::Agent, Some(&incoming_task.id), &resolution_note).await;
    emit_conflict_party_event(&state.store, ws_id, &item.run_id, conflict_id, channel_id, Some(&incoming_task.id), incoming_task.parent_task_id.as_deref(), Some(incoming_agent_id), "incoming", "resolution", round, &resolution_note).await;

    if let (Some(cp_task), Some(cp_agent)) = (counterparty_task, counterparty_agent_id) {
        let signoff = format!("{{\"approved\": true, \"feedback\": \"Counterparty '{}' verified preserved edits in [{}].\"}}", cp_task.title, conflicted_paths.join(", "));
        post_conflict_channel_msg(&state.store, channel_id, cp_agent, cp_agent, SenderType::Agent, Some(&cp_task.id), &signoff).await;
        emit_conflict_party_event(&state.store, ws_id, &item.run_id, conflict_id, channel_id, Some(&cp_task.id), incoming_task.parent_task_id.as_deref(), Some(cp_agent), "counterparty", "signoff", round, &signoff).await;
    }

    Ok(ConflictRoundOutcome::ReadyToMerge { summary: format!("Joint mock resolution completed in round {round} for [{}]", conflicted_paths.join(", ")) })
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_live_joint_conflict_resolution(
    state: &AppState, ws_id: &str, workspace_root: &Path, item: &PendingWorktreeMerge, conflict_id: &str, channel_id: &str, channel_name: &str, incoming_task: &TaskNode,
    incoming_agent_id: &str, counterparty_task: Option<&TaskNode>, counterparty_agent_id: Option<&str>, in_party: &mut LiveConflictPartyContext,
    cp_party: Option<&mut LiveConflictPartyContext>, details: &MergeConflictDetails, conflicted_paths: &[String], round: u32, human_guidance: Option<&str>, prior_feedback: Option<&str>,
) -> LokiroResult<ConflictRoundOutcome> {
    if in_party.binding.provider == AgentProvider::Mock
        && cp_party.as_deref().is_none_or(|b| b.binding.provider == AgentProvider::Mock)
    {
        return run_mock_joint_conflict_resolution(state, ws_id, item, conflict_id, channel_id, incoming_task, incoming_agent_id, counterparty_task, counterparty_agent_id, conflicted_paths, round, human_guidance).await;
    }

    let Some(in_adapter) = in_party.binding.adapter.as_deref() else {
        return Ok(ConflictRoundOutcome::Escalate { reason: in_party.binding.fallback_reason.clone().unwrap_or_else(|| { "No live adapter available for incoming conflicting task".to_string() }) });
    };

    let mut cp_party = cp_party;

    // Phase 1: Counterparty Agent A advisory proposal (round 1).
    // Fast-path: reuse persisted `handoff_summary` / `diff_summary` from `run_steps` to avoid
    // an unnecessary cold-start read-only LLM turn whenever handoff context is already available.
    let conflict_cache_key = Some(format!("lokiro:{ws_id}:conflict:{conflict_id}"));
    let cp_conflict_key = format!("conflict:{conflict_id}:counterparty");
    let in_conflict_key = format!("conflict:{conflict_id}:incoming");

    async fn resolve_conflict_party_session(
        store: &lokiro_store::Store, workspace_id: &str, run_id: &str, conflict_party_key: &str, task_id: &str, provider: AgentProvider, transport: AgentTransport,
    ) -> (Option<SharedConversationSession>, Option<SessionContinuation>, String) {
        if !is_resumable_transport(transport) { return (None, None, CONFLICT_SYSTEM_PROMPT.to_string()); }
        let compatible = |s: &SharedConversationSession| { s.provider == provider && s.transport == transport && is_resumable_transport(s.transport) };
        if let Some(existing) = load_workspace_shared_session(store, workspace_id, Some(run_id), conflict_party_key).await.filter(compatible)
        {
            let sys = existing.frozen_system_prompt.clone().unwrap_or_else(|| CONFLICT_SYSTEM_PROMPT.to_string());
            let cont = SessionContinuation::Resume { session_id: existing.conversation_id.clone() };
            return (Some(existing), Some(cont), sys);
        }
        let task_key = format!("task:{task_id}");
        if let Some(task_sess) =
            load_workspace_shared_session(store, workspace_id, Some(run_id), &task_key).await.filter(compatible)
        {
            let sys = task_sess.frozen_system_prompt.clone().unwrap_or_else(|| CONFLICT_SYSTEM_PROMPT.to_string());
            let cont = SessionContinuation::Fork { session_id: task_sess.conversation_id.clone() };
            return (Some(task_sess), Some(cont), sys);
        }
        (None, None, CONFLICT_SYSTEM_PROMPT.to_string())
    }
    if round == 1
        && let (Some(cp_task), Some(cp_agent)) = (counterparty_task, counterparty_agent_id)
    {
        let synthesized_advisory = if let Ok(steps) = state.store.list_run_steps(&item.run_id).await
            && let Some(cp_step) = steps.into_iter().find(|s| s.task_id == cp_task.id)
        {
            synthesize_counterparty_advisory_from_step(cp_task, cp_agent, conflicted_paths, cp_step.handoff_summary.as_deref(), cp_step.diff_summary.as_deref(), human_guidance)
        } else { None };

        if let Some(advisory) = synthesized_advisory {
            post_conflict_channel_msg(&state.store, channel_id, cp_agent, cp_agent, SenderType::Agent, Some(&cp_task.id), &advisory).await;
            emit_conflict_party_event(&state.store, ws_id, &item.run_id, conflict_id, channel_id, Some(&cp_task.id), incoming_task.parent_task_id.as_deref(), Some(cp_agent), "counterparty", "proposal", round, &advisory).await;
        } else if let Some(cp_ctx) = cp_party.as_deref_mut()
            && let Some(cp_adapter) = cp_ctx.binding.adapter.as_deref()
        {
            let excerpts = details.conflicted_files.iter().map(|f| format!("### {}\n{}", f.path, f.conflict_excerpt)).collect::<Vec<_>>().join("\n\n");
            let (cp_prior, cp_cont_resolved, cp_sys_prompt) = resolve_conflict_party_session(&state.store, ws_id, &item.run_id, &cp_conflict_key, &cp_task.id, cp_ctx.binding.provider, cp_ctx.binding.transport).await;
            let proposal_prompt = format!(
                "You are Counterparty Agent `{cp_agent}` for already-merged task `{cp_id}` ('{cp_title}').\n\
                 Incoming task `{in_id}` ('{in_title}', agent `{incoming_agent_id}`) hit a Git merge conflict on branch `{branch}` -> `{target}`.\n\
                 Conflict Channel: `{channel_name}` (id `{channel_id}`)\n\
                 Conflicted Files: {files}\n\
                 {guidance}\n\n\
                 ## Conflict Excerpts\n{excerpts}\n\n\
                 ## Instructions (Read-Only Advisory)\n\
                 1. Do NOT modify files in `{ws_root}`.\n\
                 2. Explain the invariants, contracts, and lines from task '{cp_title}' that MUST be preserved when integrating '{in_title}'.",
                cp_id = cp_task.id, cp_title = cp_task.title, in_id = incoming_task.id, in_title = incoming_task.title, branch = item.worktree.branch,
                target = item.target_branch, files = conflicted_paths.join(", "), guidance = human_guidance.map(|g| format!("Human Guidance: {g}")).unwrap_or_default(), ws_root = workspace_root.display(),
            );
            let step_id = format!("conflict-cp-prop-{}-r{round}", short_id(&cp_task.id));
            let cp_cont = cp_cont_resolved.or_else(|| { cp_ctx.session_id.as_ref().map(|sid| SessionContinuation::Resume { session_id: sid.clone(), }) });
            let cp_history = cp_prior.as_ref().map(|s| s.turns.clone()).unwrap_or_default();
            let cp_fallback = format!("{cp_sys_prompt}\n\n{proposal_prompt}");
            match execute_conflict_turn(
                state, cp_adapter, ws_id, workspace_root, workspace_root, &item.run_id, &step_id, cp_agent, cp_task, cp_ctx.binding.telemetry.adapter_model.clone(),
                cp_ctx.binding.effort, proposal_prompt.clone(), Some(cp_sys_prompt.clone()), cp_cont, conflict_cache_key.clone().or_else(|| cp_ctx.cache_key.clone()), cp_history, Some(cp_fallback),
            ).await
            {
                Ok((out, out_cid)) => {
                    let effective_cid = out_cid.or_else(|| extract_outcome_conversation_id(&out));
                    let preferred = extract_outcome_preferred_text(&out);
                    let msg = if preferred.is_empty() {
                        format!("Counterparty '{}' provided merge invariants for [{}].", cp_task.title, conflicted_paths.join(", "))
                    } else { preferred.to_string() };
                    if let Some(cid) = effective_cid {
                        if is_resumable_transport(cp_ctx.binding.transport) { cp_ctx.session_id = Some(cid.clone()); }
                        let mut turns = cp_prior.as_ref().map(|s| s.turns.clone()).unwrap_or_default();
                        append_session_turn_bounded(&mut turns, proposal_prompt, msg.clone());
                        let mut sess = cp_prior.unwrap_or(SharedConversationSession {
                            conversation_id: cid.clone(), provider: cp_ctx.binding.provider, transport: cp_ctx.binding.transport,
                            model: cp_ctx.binding.telemetry.effective_model.clone(), turns: Vec::new(), frozen_system_prompt: Some(cp_sys_prompt.clone()),
                            prefix_sha256: Some(short_sha256(&cp_sys_prompt)), seen_doc_versions: BTreeMap::new(), seen_message_ids: Vec::new(), seen_handoff_fingerprints: BTreeMap::new(), seen_supplement_count: 0, seen_task_ids: vec![cp_task.id.clone()],
                            pending_incremental_notes: Vec::new(), delivered_incremental_note_ids: Vec::new(), window_task_sequence: Vec::new(), clarification_rounds_by_task: BTreeMap::new(),
                        });
                        sess.conversation_id = cid;
                        sess.turns = turns;
                        sess.frozen_system_prompt = Some(cp_sys_prompt);
                        save_workspace_shared_session(&state.store, ws_id, Some(&item.run_id), &cp_conflict_key, &sess).await;
                    }
                    post_conflict_channel_msg(&state.store, channel_id, cp_agent, cp_agent, SenderType::Agent, Some(&cp_task.id), &msg).await;
                    emit_conflict_party_event(&state.store, ws_id, &item.run_id, conflict_id, channel_id, Some(&cp_task.id), incoming_task.parent_task_id.as_deref(), Some(cp_agent), "counterparty", "proposal", round, &msg).await;
                }
                Err(err) => { tracing::warn!(%conflict_id, error = %err, "counterparty proposal turn failed"); }
            }
        }
    }

    // Phase 2: Incoming Agent B edits files inside isolated worktree with bounded transcript context.
    let (in_prior, in_cont_resolved, in_sys_prompt) = resolve_conflict_party_session(&state.store, ws_id, &item.run_id, &in_conflict_key, &incoming_task.id, in_party.binding.provider, in_party.binding.transport).await;

    let transcript_msgs = state.store.list_discussion_messages(channel_id, None, Some(50)).await.unwrap_or_default();
    let seen_msg_ids: HashSet<&str> = in_prior.as_ref().map(|s| s.seen_message_ids.iter().map(String::as_str).collect()).unwrap_or_default();
    let mut updated_in_msg_ids: Vec<String> = in_prior.as_ref().map(|s| s.seen_message_ids.clone()).unwrap_or_default();
    let full_transcript = format_bounded_conflict_transcript(&transcript_msgs, CONFLICT_TRANSCRIPT_MAX_MESSAGES, CONFLICT_TRANSCRIPT_MAX_TOTAL_BYTES, CONFLICT_TRANSCRIPT_MAX_MSG_BYTES);
    let full_file_paths = conflicted_paths.iter().map(|f| format!("- `{}`", item.worktree.worktree_path.join(f).display())).collect::<Vec<_>>().join("\n");
    let delta_transcript_lines: Vec<String> = transcript_msgs.iter().filter(|m| !seen_msg_ids.contains(m.id.as_str())).map(|m| {
            if !updated_in_msg_ids.iter().any(|id| id == &m.id) { updated_in_msg_ids.push(m.id.clone()); }
            format!("- [{}]: {}", m.sender_name, m.content)
        }).collect();
    let effective_transcript = if in_prior.is_some() && round > 1 {
        if delta_transcript_lines.is_empty() { "(no new channel messages since prior round)".to_string() } else { delta_transcript_lines.join("\n") }
    } else {
        for m in &transcript_msgs { if !updated_in_msg_ids.iter().any(|id| id == &m.id) { updated_in_msg_ids.push(m.id.clone()); } }
        full_transcript.clone()
    };

    let build_resolve_prompt = |transcript_body: &str| {
        format!(
            "You are Incoming Agent `{incoming_agent_id}` for task `{in_id}` ('{in_title}').\n\
             Your worktree `{wt_dir}` has an active merge from `{target}` with conflicts in: {files}.\n\
             Conflict Channel: `{channel_name}` (id `{channel_id}`)\n\
             {feedback_line}{guidance_line}\n\n\
             ## Conflicted File Paths (Edit ONLY inside `{wt_dir}`)\n{full_file_paths}\n\n\
             ## Joint Conflict Channel Transcript\n{transcript_body}\n\n\
             ## Instructions\n\
             1. Edit ONLY the conflicted files listed above inside `{wt_dir}` to resolve every `<<<<<<<`, `=======`, and `>>>>>>>` marker while preserving BOTH parties' changes. Do NOT edit files in `{ws_root}`.\n\
             2. Do NOT run `git commit` or `git merge --abort` — Lokiro will verify markers, run counterparty sign-off, commit, and merge.\n\
             3. Complete the entire conflict resolution autonomously in a single turn. Do NOT pause to ask the user questions, request clarification, or wait for follow-up in chat.\n\
             4. Summarize the exact resolution applied.",
            in_id = incoming_task.id, in_title = incoming_task.title, wt_dir = item.worktree.worktree_path.display(), ws_root = workspace_root.display(),
            target = item.target_branch, files = conflicted_paths.join(", "), feedback_line = prior_feedback.map(|f| format!("Prior Round Feedback: {f}\n")).unwrap_or_default(),
            guidance_line = human_guidance.map(|g| format!("Human Guidance: {g}\n")).unwrap_or_default(),
        )
    };
    let resolve_prompt = build_resolve_prompt(&effective_transcript);
    let resolve_fallback = format!("{in_sys_prompt}\n\n{}", build_resolve_prompt(&full_transcript));

    let in_step_id = format!("conflict-in-res-{}-r{round}", short_id(&incoming_task.id));
    let in_cont = in_cont_resolved.or_else(|| { in_party.session_id.as_ref().map(|sid| SessionContinuation::Resume { session_id: sid.clone() }) });
    let in_history = in_prior.as_ref().map(|s| s.turns.clone()).unwrap_or_default();
    let (in_outcome, in_out_cid) = match execute_conflict_turn(
        state, in_adapter, ws_id, workspace_root, &item.worktree.worktree_path, &item.run_id, &in_step_id, incoming_agent_id, incoming_task,
        in_party.binding.telemetry.adapter_model.clone(), in_party.binding.effort, resolve_prompt.clone(), Some(in_sys_prompt.clone()), in_cont, conflict_cache_key.clone().or_else(|| in_party.cache_key.clone()), in_history, Some(resolve_fallback),
    ).await
    {
        Ok(out) => out,
        Err(err) => { return Ok(ConflictRoundOutcome::RetryNeeded { reason: format!("Incoming agent conflict resolution turn failed: {err}") }); }
    };

    let effective_in_cid = in_out_cid.or_else(|| extract_outcome_conversation_id(&in_outcome));
    if is_resumable_transport(in_party.binding.transport)
        && let Some(ref cid) = effective_in_cid
    { in_party.session_id = Some(cid.clone()); }

    let in_preferred = extract_outcome_preferred_text(&in_outcome);
    let in_summary = if in_preferred.is_empty() {
        format!("Incoming agent resolved conflicts in [{}].", conflicted_paths.join(", "))
    } else { in_preferred.to_string() };
    if let Some(cid) = effective_in_cid {
        let mut turns = in_prior.as_ref().map(|s| s.turns.clone()).unwrap_or_default();
        append_session_turn_bounded(&mut turns, resolve_prompt, in_summary.clone());
        let mut sess = in_prior.unwrap_or(SharedConversationSession {
            conversation_id: cid.clone(), provider: in_party.binding.provider, transport: in_party.binding.transport, model: in_party.binding.telemetry.effective_model.clone(), turns: Vec::new(), frozen_system_prompt: Some(in_sys_prompt.clone()),
            prefix_sha256: Some(short_sha256(&in_sys_prompt)), seen_doc_versions: BTreeMap::new(), seen_message_ids: Vec::new(), seen_handoff_fingerprints: BTreeMap::new(), seen_supplement_count: 0, seen_task_ids: vec![incoming_task.id.clone()],
            pending_incremental_notes: Vec::new(), delivered_incremental_note_ids: Vec::new(), window_task_sequence: Vec::new(), clarification_rounds_by_task: BTreeMap::new(),
        });
        sess.conversation_id = cid;
        sess.turns = turns;
        sess.seen_message_ids = updated_in_msg_ids;
        sess.frozen_system_prompt = Some(in_sys_prompt);
        save_workspace_shared_session(&state.store, ws_id, Some(&item.run_id), &in_conflict_key, &sess).await;
    }
    post_conflict_channel_msg(&state.store, channel_id, incoming_agent_id, incoming_agent_id, SenderType::Agent, Some(&incoming_task.id), &in_summary).await;
    emit_conflict_party_event(&state.store, ws_id, &item.run_id, conflict_id, channel_id, Some(&incoming_task.id), incoming_task.parent_task_id.as_deref(), Some(incoming_agent_id), "incoming", "resolution", round, &in_summary).await;

    let remaining = state.worktree_mgr.find_remaining_conflict_markers(&item.worktree.worktree_path, conflicted_paths).await?;
    if !remaining.is_empty() {
        let reason = format!("Conflict markers still present in [{}] after round {round}", remaining.join(", "));
        post_conflict_channel_msg(&state.store, channel_id, "system", "Lokiro Merge Verifier", SenderType::System, None, &reason).await;
        return Ok(ConflictRoundOutcome::RetryNeeded { reason });
    }

    // Phase 3: Counterparty Agent A joint sign-off (reuses binding, session, and cache_key).
    if let (Some(cp_task), Some(cp_agent), Some(cp_ctx)) = (
        counterparty_task, counterparty_agent_id, cp_party,
    ) && let Some(cp_adapter) = cp_ctx.binding.adapter.as_deref()
    {
        let (cp_prior, cp_cont_resolved, cp_sys_prompt) = resolve_conflict_party_session(&state.store, ws_id, &item.run_id, &cp_conflict_key, &cp_task.id, cp_ctx.binding.provider, cp_ctx.binding.transport).await;
        let diff_text = state.worktree_mgr.capture_conflict_resolution_diff(&item.worktree.worktree_path, &item.target_branch, conflicted_paths).await.unwrap_or_default();
        let signoff_prompt = format!(
            "You are Counterparty Agent `{cp_agent}` for task `{cp_id}` ('{cp_title}').\n\
             Incoming Agent `{incoming_agent_id}` ('{in_title}') resolved the conflict in [{}].\n\
             ## Proposed Resolution Diff against `{target}`\n```diff\n{diff_text}\n```\n\n\
             ## Instructions\n\
             Verify that task '{cp_title}' changes and invariants are preserved without regressions. Do NOT modify files.\n\
             Respond with JSON: {{\"approved\": true, \"feedback\": \"...\"}} or {{\"approved\": false, \"feedback\": \"...\"}}.",
            conflicted_paths.join(", "), cp_id = cp_task.id, cp_title = cp_task.title, in_title = incoming_task.title, target = item.target_branch,
        );
        let step_id = format!("conflict-cp-sign-{}-r{round}", short_id(&cp_task.id));
        let cp_cont = cp_cont_resolved.or_else(|| { cp_ctx.session_id.as_ref().map(|sid| SessionContinuation::Resume { session_id: sid.clone(), }) });
        let cp_history = cp_prior.as_ref().map(|s| s.turns.clone()).unwrap_or_default();
        let cp_fallback = format!("{cp_sys_prompt}\n\n{signoff_prompt}");
        let (signoff_out, signoff_cid) = match execute_conflict_turn(
            state, cp_adapter, ws_id, workspace_root, workspace_root, &item.run_id, &step_id, cp_agent, cp_task, cp_ctx.binding.telemetry.adapter_model.clone(),
            cp_ctx.binding.effort, signoff_prompt.clone(), Some(cp_sys_prompt.clone()), cp_cont, conflict_cache_key.or_else(|| cp_ctx.cache_key.clone()), cp_history, Some(cp_fallback),
        ).await
        {
            Ok(out) => out,
            Err(err) => { return Ok(ConflictRoundOutcome::RetryNeeded { reason: format!("Counterparty sign-off turn failed: {err}") }); }
        };

        let effective_signoff_cid =
            signoff_cid.or_else(|| extract_outcome_conversation_id(&signoff_out));
        let signoff_text = extract_outcome_preferred_text(&signoff_out);
        if let Some(cid) = effective_signoff_cid {
            if is_resumable_transport(cp_ctx.binding.transport) { cp_ctx.session_id = Some(cid.clone()); }
            let mut turns = cp_prior.as_ref().map(|s| s.turns.clone()).unwrap_or_default();
            append_session_turn_bounded(&mut turns, signoff_prompt, signoff_text.to_string());
            let mut sess = cp_prior.unwrap_or(SharedConversationSession {
                conversation_id: cid.clone(), provider: cp_ctx.binding.provider, transport: cp_ctx.binding.transport, model: cp_ctx.binding.telemetry.effective_model.clone(),
                turns: Vec::new(), frozen_system_prompt: Some(cp_sys_prompt.clone()), prefix_sha256: Some(short_sha256(&cp_sys_prompt)), seen_doc_versions: BTreeMap::new(),
                seen_message_ids: Vec::new(), seen_handoff_fingerprints: BTreeMap::new(), seen_supplement_count: 0, seen_task_ids: vec![cp_task.id.clone()],
                pending_incremental_notes: Vec::new(), delivered_incremental_note_ids: Vec::new(), window_task_sequence: Vec::new(), clarification_rounds_by_task: BTreeMap::new(),
            });
            sess.conversation_id = cid;
            sess.turns = turns;
            sess.frozen_system_prompt = Some(cp_sys_prompt);
            save_workspace_shared_session(&state.store, ws_id, Some(&item.run_id), &cp_conflict_key, &sess).await;
        }

        let (approved, feedback) = parse_conflict_signoff_verdict(signoff_text);
        post_conflict_channel_msg(&state.store, channel_id, cp_agent, cp_agent, SenderType::Agent, Some(&cp_task.id), signoff_text).await;
        emit_conflict_party_event(&state.store, ws_id, &item.run_id, conflict_id, channel_id, Some(&cp_task.id), incoming_task.parent_task_id.as_deref(), Some(cp_agent), "counterparty", "signoff", round, signoff_text).await;

        if !approved { return Ok(ConflictRoundOutcome::RetryNeeded { reason: feedback }); }
    }

    Ok(ConflictRoundOutcome::ReadyToMerge { summary: format!("Joint live resolution approved in round {round}: {in_summary}") })
}

pub(super) async fn finalize_worktree_merge_or_resolve_conflict(
    state: &AppState, item: &PendingWorktreeMerge, incoming_agent_hint: Option<&str>, approval: Option<&ApprovalRequest>, human_guidance: Option<&str>,
) -> LokiroResult<MergeFinalization> {
    let guard_key = AppState::conflict_guard_key(&item.run_id, &item.task_id);
    {
        let mut guard = state.in_flight_conflicts.lock().await;
        if !guard.insert(guard_key.clone()) {
            return Err(LokiroError::Conflict(format!("merge/conflict resolution already in flight for task '{}'", item.task_id)));
        }
    }

    let result = finalize_worktree_merge_inner(state, item, incoming_agent_hint, approval, human_guidance).await;

    state.in_flight_conflicts.lock().await.remove(&guard_key);
    result
}

#[derive(Debug, Clone, Default)]
pub(super) struct ParentMergeProgress { pub(super) parent_task_id: Option<String>, pub(super) merged_child_count: usize, pub(super) total_child_count: usize }

pub(super) async fn resolve_parent_merge_progress(store: &lokiro_store::Store, ws_id: &str, run_id: &str, task_id: &str, include_current_task: bool) -> ParentMergeProgress {
    let incoming_task = store.get_task(task_id).await.ok();
    let parent_task_id = incoming_task.and_then(|t| t.parent_task_id);
    let Some(ref pid) = parent_task_id else {
        return ParentMergeProgress { parent_task_id: None, merged_child_count: usize::from(include_current_task), total_child_count: 0 };
    };

    let all_tasks = store.list_tasks(ws_id, None).await.unwrap_or_default();
    let children: Vec<&TaskNode> = all_tasks.iter().filter(|t| { t.parent_task_id.as_deref() == Some(pid.as_str()) && t.status != TaskStatus::Cancelled }).collect();
    let total_child_count = children.len();

    let merged_events = store.list_latest_timeline(ws_id, Some(run_id), None, Some("worktree.merged"), Some(400)).await.unwrap_or_default();
    let merged_task_ids: HashSet<String> = merged_events.into_iter().filter_map(|ev| ev.task_id).collect();

    let mut merged_child_count = 0usize;
    for child in &children {
        if child.id == task_id { if include_current_task { merged_child_count += 1; } } else if merged_task_ids.contains(&child.id)
            || (child.status == TaskStatus::Done && child.isolation_mode != IsolationMode::GitWorktree)
        { merged_child_count += 1; }
    }

    ParentMergeProgress { parent_task_id, merged_child_count, total_child_count }
}

pub(super) async fn emit_worktree_merge_failed(state: &AppState, ws_id: &str, item: &PendingWorktreeMerge, agent_id: Option<&str>, err_msg: &str) {
    let progress = resolve_parent_merge_progress(&state.store, ws_id, &item.run_id, &item.task_id, false).await;
    let _ = state.store.append_audit_event(
            ws_id, Some(&item.run_id), Some(&item.task_id), agent_id, "worktree.merge_failed", "system",
            json!({ "branch": item.worktree.branch, "target_branch": item.target_branch, "parent_task_id": progress.parent_task_id, "merged_child_count": progress.merged_child_count, "total_child_count": progress.total_child_count, "error": err_msg }),
        ).await;
}

pub(super) fn collect_rollup_child_task_ids(compiled_plan: &CompiledPlan, task: &TaskNode, all_tasks: &[TaskNode]) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for t in all_tasks {
        if t.parent_task_id.as_deref() == Some(task.id.as_str())
            && t.status != TaskStatus::Cancelled
            && seen.insert(t.id.clone())
        { ids.push(t.id.clone()); }
    }
    if let Some(entry) = compiled_plan.context_plan.iter().find(|c| c.task_id == task.id)
    { for uid in &entry.upstream_handoff_task_ids { if uid != &task.id && seen.insert(uid.clone()) { ids.push(uid.clone()); } } }
    ids
}

pub(super) fn is_known_leaf_in_plan(compiled_plan: &CompiledPlan, task_id: &str) -> bool {
    compiled_plan.leaf_task_ids.iter().any(|id| id == task_id)
        || compiled_plan.tasks.iter().find(|t| t.task_id == task_id).is_some_and(|t| t.is_leaf)
}

pub(super) fn is_parent_rollup_task(compiled_plan: &CompiledPlan, task: &TaskNode, all_tasks: &[TaskNode]) -> bool {
    if is_known_leaf_in_plan(compiled_plan, &task.id) { return false; }
    !collect_rollup_child_task_ids(compiled_plan, task, all_tasks).is_empty()
}

pub(super) async fn is_task_actively_running(store: &lokiro_store::Store, task_id: &str) -> bool {
    store.get_task(task_id).await.is_ok_and(|t| matches!(t.status, TaskStatus::Claimed | TaskStatus::Running))
}

#[allow(clippy::too_many_arguments)]
async fn complete_conflict_merge_and_cleanup(
    state: &AppState, ws_id: &str, item: &PendingWorktreeMerge, conflict_id: &str, conflict_channel_id: &str, cp_task_id: Option<&str>, cp_agent_id: Option<&str>,
    incoming_agent_id: &str, rounds_attempted: Option<u32>, merge_sha: &str, branch_head_sha: Option<&str>, merged_files: &[String], summary: &str,
) -> LokiroResult<()> {
    let _ = state.store.update_worktree_merge_conflict_status(conflict_id, WorktreeConflictStatus::Resolved, rounds_attempted, Some(merge_sha), Some(summary), None).await;
    let progress = resolve_parent_merge_progress(&state.store, ws_id, &item.run_id, &item.task_id, true).await;
    let _ = state.store.append_audit_event(ws_id, Some(&item.run_id), Some(&item.task_id), Some(incoming_agent_id), "worktree.merge_conflict_resolved", "system", json!({
        "conflict_id": conflict_id, "conflict_channel_id": conflict_channel_id, "parent_task_id": progress.parent_task_id, "merged_child_count": progress.merged_child_count, "total_child_count": progress.total_child_count,
        "incoming_task_id": item.task_id, "incoming_agent_id": incoming_agent_id, "counterparty_task_id": cp_task_id, "counterparty_agent_id": cp_agent_id, "merge_sha": merge_sha, "rounds_attempted": rounds_attempted, "summary": summary,
    })).await;
    let mut resolved_by = vec![incoming_agent_id.to_string()];
    if let Some(cpa) = cp_agent_id { resolved_by.push(cpa.to_string()); }
    emit_merged_and_cleanup(state, ws_id, item, merge_sha, branch_head_sha, incoming_agent_id, merged_files, Some(&resolved_by)).await
}

async fn init_conflict_party_ctx(state: &AppState, ws_id: &str, repo_root: &Path, run_id: &str, task: &TaskNode, run_override: Option<&OrchestratorModelOverride>) -> LiveConflictPartyContext {
    let binding = resolve_live_binding(state, ws_id, repo_root, task, run_override).await;
    let (session_id, cache_key) = resolve_conflict_session_and_cache_key(state, ws_id, run_id, task, &binding).await;
    LiveConflictPartyContext { binding, session_id, cache_key }
}

pub(super) async fn finalize_worktree_merge_inner(
    state: &AppState, item: &PendingWorktreeMerge, incoming_agent_hint: Option<&str>, approval: Option<&ApprovalRequest>, human_guidance: Option<&str>,
) -> LokiroResult<MergeFinalization> {
    let ws_id = if let Some(app) = approval { app.workspace_id.clone() } else { state.store.get_run(&item.run_id).await?.workspace_id };

    let incoming_agent_id = resolve_task_agent_id(
        &state.store, &ws_id, &item.run_id, &item.task_id, incoming_agent_hint,
    ).await.unwrap_or_else(|| format!("agent-{}", short_id(&item.task_id)));

    let merge_progress_before = resolve_parent_merge_progress(&state.store, &ws_id, &item.run_id, &item.task_id, false).await;

    let existing_conflict = state.store.list_worktree_merge_conflicts(&ws_id, Some(&item.run_id)).await.unwrap_or_default().into_iter().find(|c| { c.incoming_task_id == item.task_id && c.status != WorktreeConflictStatus::Resolved });

    let _ = state.store.append_audit_event(
            &ws_id, Some(&item.run_id), Some(&item.task_id), Some(&incoming_agent_id), "worktree.merge_started", "system",
            json!({
                "branch": item.worktree.branch, "target_branch": item.target_branch, "parent_task_id": merge_progress_before.parent_task_id,
                "merged_child_count": merge_progress_before.merged_child_count, "total_child_count": merge_progress_before.total_child_count, "agent_id": incoming_agent_id,
            }),
        ).await;

    let initial_outcome = {
        let lock = state.repo_lock(item.worktree.repo_root.clone()).await;
        let _guard = lock.lock().await;
        state.worktree_mgr.merge_worktree_to_base_detailed(&item.worktree.repo_root, &item.worktree.branch, &item.target_branch).await?
    };

    let mut details = match initial_outcome {
        MergeWorktreeOutcome::Merged { merge_sha, merged_files, branch_head_sha } => {
            if let Some(ref existing) = existing_conflict {
                let summary = format!("Resolved and merged cleanly into '{}' on retry ({})", item.target_branch, merge_sha);
                complete_conflict_merge_and_cleanup(
                    state, &ws_id, item, &existing.id, existing.conflict_channel_id.as_deref().unwrap_or(""), existing.counterparty_task_id.as_deref(), existing.counterparty_agent_id.as_deref(),
                    &incoming_agent_id, Some(existing.rounds_attempted), &merge_sha, branch_head_sha.as_deref(), &merged_files, &summary,
                ).await?;
            } else {
                emit_merged_and_cleanup(state, &ws_id, item, &merge_sha, branch_head_sha.as_deref(), &incoming_agent_id, &merged_files, None).await?;
            }
            return Ok(MergeFinalization::Merged { merge_sha });
        }
        MergeWorktreeOutcome::Conflict(d) => d,
    };

    // Repo lock is NOT held across conflict resolution or agent turns.
    // Bound concurrent conflict resolutions to avoid subprocess/memory spikes and trim heap on exit.
    let _conflict_permit = state.conflict_resolution_semaphore.acquire().await.map_err(|_| LokiroError::Internal("conflict resolution semaphore closed".to_string()))?;
    let _trim_guard = ConflictMemoryTrimGuard;

    let cp_info = identify_conflicting_counterparty(&state.store, &ws_id, &item.run_id, &item.task_id, &details).await;
    let cp_task_id = cp_info.as_ref().map(|(tid, _, _)| tid.clone()).or_else(|| { existing_conflict.as_ref().and_then(|c| c.counterparty_task_id.clone()) });
    let cp_agent_id = cp_info.as_ref().and_then(|(_, aid, _)| aid.clone()).or_else(|| { existing_conflict.as_ref().and_then(|c| c.counterparty_agent_id.clone()) });

    let channel_name = build_conflict_channel_name(&item.task_id, cp_task_id.as_deref());
    let mut participants = vec![item.task_id.clone()];
    if let Some(ref cid) = cp_task_id { participants.push(cid.clone()); }
    let conflicted_paths: Vec<String> = details.conflicted_files.iter().map(|f| f.path.clone()).collect();
    let conflict_channel = state.store.ensure_conflict_channel(&ws_id, &item.run_id, &channel_name, &format!("Joint worktree merge conflict resolution for [{}]", conflicted_paths.join(", ")), participants, 40).await?;

    let now = Utc::now();
    let conflict_id = existing_conflict.as_ref().map(|c| c.id.clone()).unwrap_or_else(|| Uuid::new_v4().to_string());
    let prior_rounds = existing_conflict.as_ref().map(|c| c.rounds_attempted).unwrap_or(0);

    state.store.upsert_worktree_merge_conflict(WorktreeMergeConflictRecord {
            id: conflict_id.clone(), workspace_id: ws_id.clone(), run_id: item.run_id.clone(), incoming_task_id: item.task_id.clone(),
            incoming_agent_id: Some(incoming_agent_id.clone()), counterparty_task_id: cp_task_id.clone(), counterparty_agent_id: cp_agent_id.clone(),
            branch: item.worktree.branch.clone(), target_branch: item.target_branch.clone(), worktree_path: item.worktree.worktree_path.to_string_lossy().to_string(),
            conflicted_files: conflicted_paths.clone(), conflict_channel_id: Some(conflict_channel.id.clone()), status: WorktreeConflictStatus::Resolving,
            rounds_attempted: prior_rounds, resolved_merge_sha: None, resolution_summary: None, last_error: None, created_at: existing_conflict.as_ref().map(|c| c.created_at).unwrap_or(now), updated_at: now, resolved_at: None,
        }).await?;

    let kickoff_msg = format!(
        "Worktree merge conflict detected merging `{}` into `{}`.\nIncoming: task `{}` (agent `{}`)\nCounterparty: task `{}` (agent `{}`)\nConflicted files: {}{}",
        item.worktree.branch, item.target_branch, item.task_id, incoming_agent_id, cp_task_id.as_deref().unwrap_or("external"), cp_agent_id.as_deref().unwrap_or("unknown"), conflicted_paths.join(", "),
        human_guidance.map(|g| format!("\nHuman Guidance: {g}")).unwrap_or_default()
    );
    post_conflict_channel_msg(&state.store, &conflict_channel.id, "system", "Lokiro Merge Coordinator", SenderType::System, None, &kickoff_msg).await;

    let _ = state.store.append_audit_event(
            &ws_id, Some(&item.run_id), Some(&item.task_id), Some(&incoming_agent_id), "worktree.merge_conflict", "system",
            json!({
                "conflict_id": conflict_id, "conflict_channel_id": conflict_channel.id, "conflict_channel_name": conflict_channel.name, "branch": item.worktree.branch,
                "target_branch": item.target_branch, "parent_task_id": merge_progress_before.parent_task_id, "merged_child_count": merge_progress_before.merged_child_count,
                "total_child_count": merge_progress_before.total_child_count, "incoming_task_id": item.task_id, "incoming_agent_id": incoming_agent_id,
                "counterparty_task_id": cp_task_id, "counterparty_agent_id": cp_agent_id, "conflicted_files": conflicted_paths,
            }),
        ).await;

    let incoming_task = state.store.get_task(&item.task_id).await?;
    let cp_task = if let Some(ref tid) = cp_task_id { state.store.get_task(tid).await.ok() } else { None };
    let dispatch_mode = run_dispatch_mode(&state.store, &item.run_id).await;

    let mut total_rounds = prior_rounds;
    let mut last_failure_reason = String::from("Joint conflict resolution did not complete");
    let mut prior_feedback: Option<String> = None;
    let mut worktree_merge_prepared = false;
    let mut prepared_target_head: Option<String> = None;
    let mut active_unmerged_paths: Vec<String> = Vec::new();
    let mut live_parties: Option<(LiveConflictPartyContext, Option<LiveConflictPartyContext>)> =
        None;

    for round in 1..=MAX_CONFLICT_RESOLUTION_ROUNDS {
        total_rounds += 1;
        let current_paths: Vec<String> = details.conflicted_files.iter().map(|f| f.path.clone()).collect();

        let current_target_head =
            resolve_git_branch_head_sha(&item.worktree.repo_root, &item.target_branch).await;
        let can_reuse_prepared_wt = worktree_merge_prepared
            && prepared_target_head.is_some()
            && prepared_target_head == current_target_head
            && !active_unmerged_paths.is_empty();

        if !can_reuse_prepared_wt {
            // Operates exclusively inside the task's isolated worktree; no shared repo_lock needed.
            active_unmerged_paths = state.worktree_mgr.prepare_conflict_resolution_worktree(&item.worktree.worktree_path, &item.target_branch).await?;
            prepared_target_head =
                resolve_git_branch_head_sha(&item.worktree.repo_root, &item.target_branch).await;
            worktree_merge_prepared = true;
        }

        let round_outcome = if active_unmerged_paths.is_empty() {
            ConflictRoundOutcome::ReadyToMerge { summary: format!("Merged '{}' cleanly inside worktree during round {round}", item.target_branch) }
        } else if dispatch_mode == RunDispatchMode::Mock {
            match run_mock_joint_conflict_resolution(state, &ws_id, item, &conflict_id, &conflict_channel.id, &incoming_task, &incoming_agent_id, cp_task.as_ref(), cp_agent_id.as_deref(), &active_unmerged_paths, round, human_guidance).await
            { Ok(o) => o, Err(err) => ConflictRoundOutcome::Escalate { reason: err.to_string() } }
        } else {
            if live_parties.is_none() {
                let run_override = run_model_override(&state.store, &item.run_id).await;
                let in_ctx = init_conflict_party_ctx(state, &ws_id, &item.worktree.repo_root, &item.run_id, &incoming_task, run_override.as_ref()).await;
                let cp_ctx = if let Some(cp_t) = cp_task.as_ref() {
                    Some(init_conflict_party_ctx(state, &ws_id, &item.worktree.repo_root, &item.run_id, cp_t, run_override.as_ref()).await)
                } else { None };
                live_parties = Some((in_ctx, cp_ctx));
            }
            let (in_party, cp_party) = live_parties.as_mut().expect("initialized above");
            match run_live_joint_conflict_resolution(
                state, &ws_id, &item.worktree.repo_root, item, &conflict_id, &conflict_channel.id, &conflict_channel.name, &incoming_task, &incoming_agent_id,
                cp_task.as_ref(), cp_agent_id.as_deref(), in_party, cp_party.as_mut(), &details, &active_unmerged_paths, round, human_guidance, prior_feedback.as_deref(),
            ).await
            { Ok(o) => o, Err(err) => ConflictRoundOutcome::Escalate { reason: err.to_string() } }
        };

        match round_outcome {
            ConflictRoundOutcome::ReadyToMerge { summary } => {
                // Commit resolved conflict exclusively inside the task's isolated worktree BEFORE
                // acquiring the shared repository lock for the target-branch merge.
                let commit_msg = format!("lokiro({}): resolve merge conflict with {}", short_id(&item.task_id), cp_task_id.as_deref().map(short_id).unwrap_or_else(|| item.target_branch.clone()));
                state.worktree_mgr.commit_conflict_resolution(&item.worktree.worktree_path, &commit_msg).await?;
                worktree_merge_prepared = false;
                prepared_target_head = None;

                let merge_attempt = {
                    let lock = state.repo_lock(item.worktree.repo_root.clone()).await;
                    let _guard = lock.lock().await;
                    state.worktree_mgr.merge_worktree_to_base_detailed(&item.worktree.repo_root, &item.worktree.branch, &item.target_branch).await?
                };

                match merge_attempt {
                    MergeWorktreeOutcome::Merged { merge_sha, merged_files, branch_head_sha } => {
                        complete_conflict_merge_and_cleanup(
                            state, &ws_id, item, &conflict_id, &conflict_channel.id, cp_task_id.as_deref(), cp_agent_id.as_deref(), &incoming_agent_id, Some(total_rounds), &merge_sha, branch_head_sha.as_deref(), &merged_files, &summary,
                        ).await?;
                        return Ok(MergeFinalization::Merged { merge_sha });
                    }
                    MergeWorktreeOutcome::Conflict(next_details) => {
                        details = next_details;
                        last_failure_reason = format!("Target branch '{}' advanced while merging; re-resolving [{}]", item.target_branch, current_paths.join(", "));
                        prior_feedback = Some(last_failure_reason.clone());
                    }
                }
            }
            ConflictRoundOutcome::RetryNeeded { reason } => {
                // Preserve in-progress worktree edits so the next round can apply incremental
                // fixes when `target_branch` HEAD has not moved.
                last_failure_reason = reason.clone();
                prior_feedback = Some(reason);
            }
            ConflictRoundOutcome::Escalate { reason } => {
                if worktree_merge_prepared {
                    let _ = state.worktree_mgr.abort_worktree_merge(&item.worktree.worktree_path).await;
                    worktree_merge_prepared = false;
                }
                last_failure_reason = reason;
                break;
            }
        }
    }

    // Escalate to HITL FileConflictOverride while preserving worktree & pending merge for retry.
    if worktree_merge_prepared { let _ = state.worktree_mgr.abort_worktree_merge(&item.worktree.worktree_path).await; }
    let _ = persist_pending_worktree_merge(&state.store, item).await;

    let _ = state.store.update_worktree_merge_conflict_status(&conflict_id, WorktreeConflictStatus::Escalated, Some(total_rounds), None, None, Some(&last_failure_reason)).await;

    let escalated_paths: Vec<String> = details.conflicted_files.iter().map(|f| f.path.clone()).collect();
    let app = state.store.create_approval(ApprovalRequest {
            id: Uuid::new_v4().to_string(), workspace_id: ws_id.clone(), run_id: Some(item.run_id.clone()), task_id: Some(item.task_id.clone()),
            agent_id: Some(incoming_agent_id.clone()), kind: ApprovalKind::FileConflictOverride, title: format!("Worktree Merge Conflict: {}", incoming_task.title),
            description: format!("Joint two-agent conflict resolution could not auto-merge '{}' into '{}' ({last_failure_reason}). Inspect channel '{}' and approve/retry.", item.worktree.branch, item.target_branch, conflict_channel.name),
            payload: json!({
                "conflict_id": conflict_id, "conflict_channel_id": conflict_channel.id, "conflict_channel_name": conflict_channel.name, "conflicted_files": escalated_paths,
                "incoming_task_id": item.task_id, "incoming_agent_id": incoming_agent_id, "counterparty_task_id": cp_task_id, "counterparty_agent_id": cp_agent_id,
                "worktree_path": item.worktree.worktree_path.to_string_lossy(), "branch": item.worktree.branch, "target_branch": item.target_branch, "error": last_failure_reason,
            }),
            status: ApprovalStatus::Pending, decided_by: None, decision_note: None, created_at: Utc::now(), decided_at: None,
        }).await?;

    let merge_progress_escalated = resolve_parent_merge_progress(&state.store, &ws_id, &item.run_id, &item.task_id, false).await;
    let _ = state.store.append_audit_event(
            &ws_id, Some(&item.run_id), Some(&item.task_id), Some(&incoming_agent_id), "worktree.merge_conflict_escalated", "system",
            json!({
                "conflict_id": conflict_id, "approval_id": app.id, "conflict_channel_id": conflict_channel.id, "parent_task_id": merge_progress_escalated.parent_task_id,
                "merged_child_count": merge_progress_escalated.merged_child_count, "total_child_count": merge_progress_escalated.total_child_count, "conflicted_files": escalated_paths, "error": last_failure_reason,
            }),
        ).await;

    Ok(MergeFinalization::Escalated { conflict_id, approval_id: app.id, })
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn emit_merged_and_cleanup(
    state: &AppState, ws_id: &str, item: &PendingWorktreeMerge, merge_sha: &str, head_sha: Option<&str>, agent_id: &str, changed_files: &[String], conflict_resolved_by: Option<&[String]>,
) -> LokiroResult<()> {
    let merge_progress = resolve_parent_merge_progress(&state.store, ws_id, &item.run_id, &item.task_id, true).await;
    let mut payload = json!({
        "branch": item.worktree.branch, "target_branch": item.target_branch, "merge_sha": merge_sha, "head_sha": head_sha, "agent_id": agent_id,
        "changed_files": changed_files, "parent_task_id": merge_progress.parent_task_id, "merged_child_count": merge_progress.merged_child_count, "total_child_count": merge_progress.total_child_count,
    });
    if let Some(parties) = conflict_resolved_by
        && let Some(obj) = payload.as_object_mut()
    { obj.insert("conflict_resolved_by".to_string(), json!(parties)); }

    let _ = take_pending_worktree_merge_item(&state.store, &item.run_id, &item.task_id).await;
    let _ = state.store.append_audit_event(ws_id, Some(&item.run_id), Some(&item.task_id), Some(agent_id), "worktree.merged", "system", payload).await;

    let cleanup_res = {
        let lock = state.repo_lock(item.worktree.repo_root.clone()).await;
        let _guard = lock.lock().await;
        state.worktree_mgr.cleanup_worktree(&item.worktree.repo_root, &item.worktree.worktree_path, Some(&item.worktree.branch)).await
    };

    match cleanup_res {
        Ok(()) => {
            let _ = state.store.append_audit_event(
                ws_id, Some(&item.run_id), Some(&item.task_id), Some(agent_id), "worktree.removed", "system",
                json!({ "branch": item.worktree.branch, "parent_task_id": merge_progress.parent_task_id, "worktree_path": item.worktree.worktree_path.to_string_lossy() }),
            ).await;
        }
        Err(err) => {
            tracing::warn!(
                run_id = %item.run_id,
                task_id = %item.task_id,
                error = %err,
                "post-merge worktree cleanup failed after branch was already merged"
            );
        }
    }

    Ok(())
}

pub(super) async fn retry_conflict_resolution(state: &AppState, conflict_id: &str, human_guidance: Option<&str>) -> LokiroResult<Option<MergeFinalization>> {
    let rec = state.store.get_worktree_merge_conflict(conflict_id).await?;
    if rec.status == WorktreeConflictStatus::Resolved { return Ok(None); }

    let ws = state.store.get_workspace(&rec.workspace_id).await?;
    let pending = peek_pending_worktree_merge_item(&state.store, &rec.run_id, &rec.incoming_task_id).await.unwrap_or_else(|| PendingWorktreeMerge {
            worktree: WorktreeInfo { repo_root: std::path::PathBuf::from(&ws.root_path), worktree_path: std::path::PathBuf::from(&rec.worktree_path), branch: rec.branch.clone(), base_ref: rec.target_branch.clone() },
            target_branch: rec.target_branch.clone(), run_id: rec.run_id.clone(), task_id: rec.incoming_task_id.clone(),
        });

    let outcome = match finalize_worktree_merge_or_resolve_conflict(state, &pending, rec.incoming_agent_id.as_deref(), None, human_guidance).await
    {
        Ok(outcome) => outcome,
        Err(err) => {
            if !is_merge_already_in_flight_err(&err) {
                let _ = persist_pending_worktree_merge(&state.store, &pending).await;
                emit_worktree_merge_failed(state, &rec.workspace_id, &pending, rec.incoming_agent_id.as_deref(), &err.to_string()).await;
            }
            return Err(err);
        }
    };

    if matches!(outcome, MergeFinalization::Merged { .. }) {
        // Auto-resolve any still-pending FileConflictOverride approvals tied to this conflict so
        // manual retry via `/api/v1/worktree-conflicts/{id}/retry` settles the approval gate
        // without triggering a duplicate retry or duplicate dispatch.
        if let Ok(pending_approvals) = state.store.list_approvals(&rec.workspace_id, Some(ApprovalStatus::Pending)).await
        {
            for app in pending_approvals {
                if app.kind == ApprovalKind::FileConflictOverride
                    && app.payload.get("conflict_id").and_then(Value::as_str)
                        == Some(conflict_id)
                {
                    let _ = state.mark_approval_handled(&app.id).await;
                    let _ = state.store.resolve_approval_with_options(&app.id, true, "system:conflict_retry", human_guidance.or(Some("Auto-resolved after worktree conflict merge succeeded")), false).await;
                }
            }
        }
        advance_and_dispatch_run(state, &rec.workspace_id, &rec.run_id).await;
    }

    Ok(Some(outcome))
}

pub(super) async fn cleanup_worktree_only(state: &AppState, item: &PendingWorktreeMerge) -> LokiroResult<()> {
    let _ = take_pending_worktree_merge_item(&state.store, &item.run_id, &item.task_id).await;
    {
        let lock = state.repo_lock(item.worktree.repo_root.clone()).await;
        let _guard = lock.lock().await;
        state.worktree_mgr.cleanup_worktree(&item.worktree.repo_root, &item.worktree.worktree_path, Some(&item.worktree.branch)).await?;
    }

    let ws_id = state.store.get_run(&item.run_id).await?.workspace_id;
    let _ = state.store.append_audit_event(&ws_id, Some(&item.run_id), Some(&item.task_id), None, "worktree.removed", "system", json!({ "branch": item.worktree.branch, "worktree_path": item.worktree.worktree_path.to_string_lossy() })).await;

    Ok(())
}

/// Best-effort cleanup of persisted pending Git worktrees orphaned by task deletion.
pub(crate) async fn cleanup_orphaned_worktree_records(state: &AppState, records: Vec<PendingWorktreeMergeRecord>) {
    for rec in records {
        let item = record_to_pending_merge(rec);
        if let Err(err) = cleanup_worktree_only(state, &item).await {
            tracing::warn!(run_id = %item.run_id, task_id = %item.task_id, worktree_path = %item.worktree.worktree_path.display(), error = %err, "best-effort cleanup of orphaned worktree failed after task deletion");
        }
    }
}
