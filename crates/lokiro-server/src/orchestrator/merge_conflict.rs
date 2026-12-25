use super::*;

const MAX_CONFLICT_RESOLUTION_ROUNDS: u32 = 3;
const MAX_TARGET_ADVANCE_RETRIES: u32 = 8;
pub(super) const CONFLICT_TRANSCRIPT_MAX_MESSAGES: usize = 12;
pub(super) const CONFLICT_TRANSCRIPT_MAX_TOTAL_BYTES: usize = 12 * 1024;
pub(super) const CONFLICT_TRANSCRIPT_MAX_MSG_BYTES: usize = 2 * 1024;
const CONFLICT_STEP_CONTEXT_MAX_BYTES: usize = 2 * 1024;
const CONFLICT_TIMELINE_RUN_WINDOW: usize = 32;
const CONFLICT_TIMELINE_WS_WINDOW: usize = 64;
const CONFLICT_SYSTEM_PROMPT: &str = "You are participating in Lokiro two-party Git worktree merge conflict resolution. Follow each phase's exact read-only or edit instructions, preserve both parties' invariants, and never run `git commit` or `git merge --abort`.";

struct ConflictMemoryTrimGuard;
impl Drop for ConflictMemoryTrimGuard { fn drop(&mut self) { trim_process_memory(false); } }

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum MergeFinalization { Merged { merge_sha: String }, Escalated { conflict_id: String, approval_id: String } }
#[derive(Debug, Clone)]
enum ConflictRoundOutcome { ReadyToMerge { summary: String }, RetryNeeded { reason: String }, Escalate { reason: String } }
#[derive(Debug, Clone, Default)]
pub(super) struct ParentMergeProgress { pub(super) parent_task_id: Option<String>, pub(super) merged_child_count: usize, pub(super) total_child_count: usize }

async fn resolve_task_agent_id(store: &lokiro_store::Store, workspace_id: &str, run_id: &str, task_id: &str, hint: Option<&str>) -> Option<String> {
    if let Some(h) = clean_non_empty_str(hint) { return Some(h); }
    if let Ok(steps) = store.list_run_steps(run_id).await && let Some(aid) = steps.into_iter().find(|s| s.task_id == task_id).and_then(|s| s.agent_id).filter(|s| !s.trim().is_empty()) { return Some(aid); }
    if let Ok(task) = store.get_task(task_id).await && let Some(aid) = task.assigned_agent_id.filter(|s| !s.trim().is_empty()) { return Some(aid); }
    for (rid, win) in [(Some(run_id), CONFLICT_TIMELINE_RUN_WINDOW), (None, CONFLICT_TIMELINE_WS_WINDOW)] {
        if let Ok(events) = store.list_latest_timeline(workspace_id, rid, Some(0), None, Some(win)).await
            && let Some(aid) = events.into_iter().rev().find_map(|ev| (ev.task_id.as_deref() == Some(task_id) && matches!(ev.event_type.as_str(), "task.handoff" | "orchestrator.step_dispatched" | "task.claimed")).then_some(ev.agent_id).flatten().filter(|s| !s.trim().is_empty()))
        { return Some(aid); }
    }
    None
}

async fn match_merged_events_to_counterparty(
    store: &lokiro_store::Store, workspace_id: &str, run_id: &str, incoming_task_id: &str, target_commits: &HashSet<&str>, conflicted_paths: &[String], events: Vec<AuditEvent>,
) -> Option<(String, Option<String>, Option<String>)> {
    for ev in events.into_iter().rev() {
        let Some(cp_tid) = ev.task_id.as_deref().filter(|id| *id != incoming_task_id) else { continue; };
        let (merge_sha, head_sha) = (ev.payload.get("merge_sha").and_then(Value::as_str).map(str::to_string), ev.payload.get("head_sha").and_then(Value::as_str).map(str::to_string));
        let sha_match = merge_sha.as_deref().is_some_and(|s| target_commits.contains(s)) || head_sha.as_deref().is_some_and(|s| target_commits.contains(s));
        let file_match = ev.payload.get("changed_files").and_then(Value::as_array).is_some_and(|a| a.iter().filter_map(Value::as_str).any(|p| conflicted_paths.iter().any(|cp| cp == p)));
        if sha_match || file_match {
            let cp_agent = ev.payload.get("agent_id").and_then(Value::as_str).map(str::to_string).or(ev.agent_id.clone());
            return Some((cp_tid.to_string(), resolve_task_agent_id(store, workspace_id, run_id, cp_tid, cp_agent.as_deref()).await, merge_sha));
        }
    }
    None
}

pub(super) async fn identify_conflicting_counterparty(
    store: &lokiro_store::Store, workspace_id: &str, run_id: &str, incoming_task_id: &str, conflict: &MergeConflictDetails,
) -> Option<(String, Option<String>, Option<String>)> {
    let target_commits: HashSet<&str> = conflict.conflicted_files.iter().flat_map(|f| f.target_commits.iter().map(String::as_str)).collect();
    let conflicted_paths: Vec<String> = conflict.conflicted_files.iter().map(|f| f.path.clone()).collect();
    for (rid, win) in [(Some(run_id), CONFLICT_TIMELINE_RUN_WINDOW), (None, CONFLICT_TIMELINE_WS_WINDOW)] {
        if let Ok(events) = store.list_latest_timeline(workspace_id, rid, Some(0), Some("worktree.merged"), Some(win)).await
            && let Some(found) = match_merged_events_to_counterparty(store, workspace_id, run_id, incoming_task_id, &target_commits, &conflicted_paths, events).await
        { return Some(found); }
    }
    for step in store.list_run_steps(run_id).await.unwrap_or_default().into_iter().filter(|s| s.task_id != incoming_task_id && s.status == TaskStatus::Done) {
        if let Ok(t) = store.get_task(&step.task_id).await && !t.write_scope.is_empty() && scopes_overlap(&t.write_scope, &conflicted_paths) {
            return Some((t.id.clone(), resolve_task_agent_id(store, workspace_id, run_id, &t.id, step.agent_id.as_deref()).await, None));
        }
    }
    None
}

async fn post_conflict_channel_msg(store: &lokiro_store::Store, channel_id: &str, sender_id: &str, sender_name: &str, sender_type: SenderType, task_id: Option<&str>, content: &str) {
    match store.post_discussion_message(channel_id, sender_id, sender_name, sender_type, task_id, content, None).await {
        Ok(_) => {}
        Err(LokiroError::PolicyViolation(_)) if sender_type == SenderType::Agent => { let _ = store.post_discussion_message(channel_id, sender_id, sender_name, SenderType::System, task_id, content, None).await; }
        Err(err) => tracing::debug!(%channel_id, error = %err, "failed to post conflict channel message"),
    }
}

fn truncate_utf8_bytes(input: &str, max_bytes: usize) -> String { lokiro_core::truncate_utf8_bytes(input, max_bytes, "\n... [truncated]") }

pub(super) fn format_bounded_conflict_transcript(messages: &[DiscussionMessage], max_messages: usize, max_total_bytes: usize, max_per_msg_bytes: usize) -> String {
    if messages.is_empty() || max_messages == 0 || max_total_bytes == 0 { return String::new(); }
    let tail = &messages[messages.len().saturating_sub(max_messages)..];
    let (mut selected_rev, mut used) = (Vec::with_capacity(tail.len()), 0usize);
    for msg in tail.iter().rev() {
        let f = format!("- [{}]: {}", msg.sender_name, truncate_utf8_bytes(&msg.content, max_per_msg_bytes));
        let sep = usize::from(!selected_rev.is_empty());
        if used + sep + f.len() <= max_total_bytes { used += sep + f.len(); selected_rev.push(f); }
        else { if selected_rev.is_empty() { selected_rev.push(truncate_utf8_bytes(&f, max_total_bytes)); } break; }
    }
    selected_rev.reverse();
    selected_rev.join("\n")
}

pub(super) fn synthesize_counterparty_advisory_from_step(
    cp_task: &TaskNode, cp_agent: &str, conflicted_paths: &[String], handoff_summary: Option<&str>, diff_summary: Option<&str>, human_guidance: Option<&str>,
) -> Option<String> {
    let (handoff, diff) = (handoff_summary.map(str::trim).filter(|s| !s.is_empty()), diff_summary.map(str::trim).filter(|s| !s.is_empty()));
    if handoff.is_none() && diff.is_none() { return None; }
    let mut sections = vec![format!("[Structured Preservation Constraints] Counterparty task `{}` ('{}', agent `{}`) already merged changes affecting [{}]. Preserve its contracts and edits when integrating.", cp_task.id, cp_task.title, cp_agent, conflicted_paths.join(", "))];
    for (lbl, opt) in [("Handoff Summary", handoff), ("Merged Diff Context", diff), ("Human Guidance", human_guidance.map(str::trim).filter(|s| !s.is_empty()))] {
        if let Some(v) = opt { sections.push(format!("{lbl}:\n{}", truncate_utf8_bytes(v, CONFLICT_STEP_CONTEXT_MAX_BYTES))); }
    }
    Some(sections.join("\n\n"))
}

struct LiveConflictPartyContext { binding: ResolvedLiveBinding, session_id: Option<String>, cache_key: Option<String> }

pub(super) async fn resolve_conflict_session_and_cache_key(
    state: &AppState, workspace_id: &str, run_id: &str, task: &TaskNode, binding: &ResolvedLiveBinding,
) -> (Option<String>, Option<String>) {
    let session_key = task.parent_task_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&task.id);
    let mut prior = load_workspace_shared_session(&state.store, workspace_id, Some(run_id), session_key).await;
    if prior.is_none() && session_key != task.id {
        for key in [format!("task:{}", task.id), task.id.clone()] {
            if let Some(s) = load_workspace_shared_session(&state.store, workspace_id, Some(run_id), &key).await { prior = Some(s); break; }
        }
    }
    let prefix_seed = prior.as_ref().and_then(|s| s.prefix_sha256.as_deref()).map(str::trim).filter(|s| !s.is_empty()).unwrap_or(session_key);
    let cache_key = Some(lokiro_core::derive_prompt_cache_key(workspace_id, prefix_seed));
    if !is_resumable_transport(binding.transport) || !shared_conversation_enabled(task) { return (None, cache_key); }
    if let Some(s) = prior && s.provider == binding.provider && is_resumable_transport(s.transport) && s.transport == binding.transport && !s.conversation_id.trim().is_empty() { return (Some(s.conversation_id), cache_key); }
    if let Some(cid) = read_nonempty_json_str(&task.metadata, "shared_conversation_id").or_else(|| read_nonempty_json_str(&task.metadata, "parent_conversation_id"))
        && task.metadata.get("shared_conversation_provider").and_then(Value::as_str).is_none_or(|p| p == binding.provider.as_str())
        && task.metadata.get("shared_conversation_transport").and_then(Value::as_str).is_none_or(|t| t == binding.transport.as_str())
    { return (Some(cid), cache_key); }
    (None, cache_key)
}

pub(super) fn resolve_conflict_markers_combined(raw: &str) -> Option<String> {
    let (mut out, mut lines, mut saw_conflict) = (String::with_capacity(raw.len()), raw.lines().peekable(), false);
    while let Some(line) = lines.next() {
        if line.starts_with("<<<<<<<") {
            saw_conflict = true;
            let (mut ours, mut theirs, mut in_theirs, mut closed) = (Vec::new(), Vec::new(), false, false);
            for inner in lines.by_ref() {
                if inner.starts_with("<<<<<<<") { return None; }
                else if inner.starts_with("=======") { if in_theirs { return None; } in_theirs = true; }
                else if inner.starts_with(">>>>>>>") { if !in_theirs { return None; } closed = true; break; }
                else if in_theirs { theirs.push(inner); } else { ours.push(inner); }
            }
            if !closed { return None; }
            let mut theirs_set = HashSet::with_capacity(theirs.len());
            for l in theirs { theirs_set.insert(l); out.push_str(l); out.push('\n'); }
            for l in ours { if l.trim().is_empty() || !theirs_set.contains(l) { out.push_str(l); out.push('\n'); } }
        } else if line.starts_with("=======") || line.starts_with(">>>>>>>") { return None; }
        else { out.push_str(line); out.push('\n'); }
    }
    Some(if saw_conflict { out } else { raw.to_string() })
}

fn parse_conflict_signoff_verdict(summary: &str) -> (bool, String) {
    let t = summary.trim();
    if let Some(s) = t.find('{') && let Some(e) = t.rfind('}') && let Ok(v) = serde_json::from_str::<Value>(&t[s..=e]) && let Some(ok) = v.get("approved").and_then(Value::as_bool) {
        return (ok, v.get("feedback").and_then(Value::as_str).unwrap_or(t).to_string());
    }
    let l = t.to_ascii_lowercase();
    (!(l.contains("\"approved\":false") || l.contains("\"approved\": false") || l.starts_with("reject") || l.contains("not approved")), t.to_string())
}

async fn resolve_conflict_party_session(
    store: &lokiro_store::Store, workspace_id: &str, run_id: &str, conflict_party_key: &str, task_id: &str, provider: AgentProvider, transport: AgentTransport,
) -> (Option<SharedConversationSession>, Option<SessionContinuation>, String) {
    if !is_resumable_transport(transport) { return (None, None, CONFLICT_SYSTEM_PROMPT.to_string()); }
    let compat = |s: &SharedConversationSession| s.provider == provider && s.transport == transport && is_resumable_transport(s.transport);
    for (key, fork) in [(conflict_party_key.to_string(), false), (format!("task:{task_id}"), true)] {
        if let Some(s) = load_workspace_shared_session(store, workspace_id, Some(run_id), &key).await.filter(compat) {
            let (sys, cid) = (s.frozen_system_prompt.clone().unwrap_or_else(|| CONFLICT_SYSTEM_PROMPT.to_string()), s.conversation_id.clone());
            let cont = if fork { SessionContinuation::Fork { session_id: cid } } else { SessionContinuation::Resume { session_id: cid } };
            return (Some(s), Some(cont), sys);
        }
    }
    (None, None, CONFLICT_SYSTEM_PROMPT.to_string())
}

struct ConflictSession<'a> {
    state: &'a AppState, ws_id: &'a str, item: &'a PendingWorktreeMerge, conflict_id: &'a str, channel_id: &'a str, channel_name: &'a str,
    incoming_task: &'a TaskNode, incoming_agent_id: &'a str, cp_task: Option<&'a TaskNode>, cp_agent_id: Option<&'a str>, human_guidance: Option<&'a str>,
}

struct PartyTurnSpec<'a> {
    working_dir: &'a Path, step_id: String, agent_id: &'a str, task: &'a TaskNode, conflict_party_key: &'a str,
    conflict_cache_key: Option<String>, prompt: String, fallback_body: Option<String>, seen_msg_ids: Option<Vec<String>>,
}

impl ConflictSession<'_> {
    async fn post_party_msg(&self, task_id: &str, agent_id: &str, role: &str, phase: &str, round: u32, content: &str) {
        post_conflict_channel_msg(&self.state.store, self.channel_id, agent_id, agent_id, SenderType::Agent, Some(task_id), content).await;
        let _ = self.state.store.append_audit_event(
            self.ws_id, Some(&self.item.run_id), Some(task_id), Some(agent_id), "worktree.conflict_party_responded", &format!("agent:{agent_id}"),
            json!({ "conflict_id": self.conflict_id, "conflict_channel_id": self.channel_id, "parent_task_id": self.incoming_task.parent_task_id, "role": role, "phase": phase, "round": round, "summary": content }),
        ).await;
    }

    async fn run_party_turn(
        &self, party: &mut LiveConflictPartyContext, prior: Option<SharedConversationSession>, cont_resolved: Option<SessionContinuation>, sys_prompt: String, spec: PartyTurnSpec<'_>,
    ) -> LokiroResult<String> {
        let Some(adapter) = party.binding.adapter.as_deref() else { return Err(LokiroError::Runtime("no live adapter for conflict party".into())); };
        let ((provider, transport), (events_tx, mut events_rx)) = ((adapter.provider(), adapter.transport()), mpsc::channel(32));
        let (st_c, ws_c, rid_c, tid_c, aid_c, step_c) = (self.state.store.clone(), self.ws_id.to_string(), self.item.run_id.clone(), spec.task.id.clone(), spec.agent_id.to_string(), spec.step_id.clone());
        let relay = tokio::spawn(async move {
            let (actor, mut cid) = (format!("agent:{aid_c}"), None);
            while let Some(evt) = events_rx.recv().await {
                match evt {
                    AdapterEvent::Progress { percent, message, .. } => { let _ = st_c.append_audit_event(&ws_c, Some(&rid_c), Some(&tid_c), Some(&aid_c), "task.progress", &actor, json!({ "phase": "conflict_resolution", "step_id": step_c, "percent": percent, "message": message })).await; }
                    AdapterEvent::ConversationState { conversation_id, provider, model, run_state, summary, .. } => {
                        if !conversation_id.trim().is_empty() { cid = Some(conversation_id.clone()); }
                        let _ = st_c.append_audit_event(&ws_c, Some(&rid_c), Some(&tid_c), Some(&aid_c), "task.conversation_state", &actor, json!({ "phase": "conflict_resolution", "step_id": step_c, "conversation_id": conversation_id, "provider": provider, "model": model, "run_state": run_state, "summary": summary })).await;
                    }
                    _ => {}
                }
            }
            cid
        });

        let mut meta = spec.task.metadata.clone();
        let resolved_ws_root = enrich_workspace_exec_metadata(self.state, &mut meta, self.ws_id, &self.item.worktree.repo_root).await;
        if let Some(obj) = meta.as_object_mut() { obj.insert("fallback_full_prompt".into(), json!(format!("{sys_prompt}\n\n{}", spec.fallback_body.as_deref().unwrap_or(&spec.prompt)))); }
        let prompt_for_usage = if !sys_prompt.trim().is_empty() && !spec.prompt.starts_with(&sys_prompt) { format!("{sys_prompt}\n\n{}", spec.prompt) } else { spec.prompt.clone() };
        let cont = cont_resolved.or_else(|| party.session_id.as_ref().map(|sid| SessionContinuation::Resume { session_id: sid.clone() }));
        let cache_key = spec.conflict_cache_key.or_else(|| party.cache_key.clone()).or_else(|| Some(format!("lokiro:{}:conflict:{}", self.ws_id, spec.task.id)));
        let ctx = ExecutionContext {
            workspace_id: self.ws_id.into(), run_id: Some(self.item.run_id.clone()), step_id: spec.step_id.clone(), agent_id: spec.agent_id.into(), task: spec.task.clone(),
            workspace_root: resolved_ws_root, working_dir: spec.working_dir.to_path_buf(), mcp_server_url: Some(format!("http://127.0.0.1:{}/mcp", self.state.http_port)),
            prompt: spec.prompt.clone(), system_prompt: Some(sys_prompt.clone()), session_continuation: cont, cache_key, conversation_history: prior.as_ref().map(|s| s.turns.clone()).unwrap_or_default(),
            model: party.binding.telemetry.adapter_model.clone(), effort: party.binding.effort, approval_handler: None, metadata: meta,
        };
        let outcome = adapter.execute(ctx, events_tx).await?;
        let effective_cid = relay.await.ok().flatten().or_else(|| outcome.raw_output.as_ref().and_then(|r| lokiro_core::read_first_nonempty_json_str(r, &["conversation_id", "thread_id", "response_id"])));
        record_step_usage(self.state, self.ws_id, Some(&self.item.run_id), Some(&spec.task.id), Some(&spec.step_id), Some(spec.agent_id), provider, transport, party.binding.telemetry.adapter_model.as_deref(), "conflict_resolution", &prompt_for_usage, &outcome).await;
        let preferred = outcome.raw_output.as_ref().and_then(|v| v.get("assistant_text")).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).unwrap_or_else(|| outcome.summary.trim()).to_string();

        if let Some(cid) = effective_cid {
            if is_resumable_transport(party.binding.transport) { party.session_id = Some(cid.clone()); }
            let mut turns = prior.as_ref().map(|s| s.turns.clone()).unwrap_or_default();
            append_session_turn_bounded(&mut turns, spec.prompt, preferred.clone());
            let mut sess = prior.unwrap_or_else(|| { let mut s = new_shared_session(cid.clone(), party.binding.provider, party.binding.transport, party.binding.telemetry.effective_model.clone(), vec![spec.task.id.clone()]); s.prefix_sha256 = Some(short_sha256(&sys_prompt)); s });
            (sess.conversation_id, sess.turns, sess.frozen_system_prompt) = (cid, turns, Some(sys_prompt));
            if let Some(mids) = spec.seen_msg_ids { sess.seen_message_ids = mids; }
            save_workspace_shared_session(&self.state.store, self.ws_id, Some(&self.item.run_id), spec.conflict_party_key, &sess).await;
        }
        Ok(preferred)
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_counterparty_turn(&self, cp_ctx: &mut LiveConflictPartyContext, cp_task: &TaskNode, cp_agent: &str, cp_key: &str, cache_key: Option<String>, step_id: String, prompt: String) -> LokiroResult<String> {
        let (prior, cont, sys) = resolve_conflict_party_session(&self.state.store, self.ws_id, &self.item.run_id, cp_key, &cp_task.id, cp_ctx.binding.provider, cp_ctx.binding.transport).await;
        let spec = PartyTurnSpec { working_dir: &self.item.worktree.repo_root, step_id, agent_id: cp_agent, task: cp_task, conflict_party_key: cp_key, conflict_cache_key: cache_key, prompt, fallback_body: None, seen_msg_ids: None };
        self.run_party_turn(cp_ctx, prior, cont, sys, spec).await
    }

    async fn run_mock_round(&self, conflicted_paths: &[String], round: u32) -> LokiroResult<ConflictRoundOutcome> {
        let joined = conflicted_paths.join(", ");
        if let (Some(cp_task), Some(cp_agent)) = (self.cp_task, self.cp_agent_id) {
            self.post_party_msg(&cp_task.id, cp_agent, "counterparty", "proposal", round, &format!("[Round {round} Proposal] Counterparty task '{}' ({}) requires preserving its merged edits in [{joined}].{}", cp_task.title, cp_agent, self.human_guidance.map(|g| format!(" Human guidance: {g}")).unwrap_or_default())).await;
        }
        if self.incoming_task.metadata.get("mock_conflict_fail").and_then(Value::as_bool) == Some(true) {
            let reason = "Incoming mock worker simulated unresolvable conflict (mock_conflict_fail=true)".to_string();
            self.post_party_msg(&self.incoming_task.id, self.incoming_agent_id, "incoming", "resolution", round, &reason).await;
            return Ok(ConflictRoundOutcome::Escalate { reason });
        }
        for rel in conflicted_paths {
            let full = self.item.worktree.worktree_path.join(rel);
            let raw = tokio::fs::read_to_string(&full).await.map_err(|e| LokiroError::Runtime(format!("failed to read conflicted file {}: {e}", full.display())))?;
            let Some(resolved) = resolve_conflict_markers_combined(&raw) else { return Ok(ConflictRoundOutcome::RetryNeeded { reason: format!("malformed conflict markers in {rel}") }); };
            tokio::fs::write(&full, resolved).await.map_err(|e| LokiroError::Runtime(format!("failed to write resolved file {}: {e}", full.display())))?;
        }
        self.post_party_msg(&self.incoming_task.id, self.incoming_agent_id, "incoming", "resolution", round, &format!("[Round {round} Resolution] Incoming task '{}' ({}) combined both parties' edits in [{joined}] with zero conflict markers.", self.incoming_task.title, self.incoming_agent_id)).await;
        if let (Some(cp_task), Some(cp_agent)) = (self.cp_task, self.cp_agent_id) {
            self.post_party_msg(&cp_task.id, cp_agent, "counterparty", "signoff", round, &format!("{{\"approved\": true, \"feedback\": \"Counterparty '{}' verified preserved edits in [{joined}].\"}}", cp_task.title)).await;
        }
        Ok(ConflictRoundOutcome::ReadyToMerge { summary: format!("Joint mock resolution completed in round {round} for [{joined}]") })
    }

    async fn run_mock_local_wip_round(&self, wt_dir: &Path, conflicted_paths: &[String], round: u32) -> LokiroResult<ConflictRoundOutcome> {
        let joined = conflicted_paths.join(", ");
        if self.incoming_task.metadata.get("mock_conflict_fail").and_then(Value::as_bool) == Some(true) {
            let reason = "Incoming mock worker simulated unresolvable local working-tree conflict (mock_conflict_fail=true)".to_string();
            self.post_party_msg(&self.incoming_task.id, self.incoming_agent_id, "incoming", "resolution", round, &reason).await;
            return Ok(ConflictRoundOutcome::Escalate { reason });
        }
        for rel in conflicted_paths {
            let full = wt_dir.join(rel);
            let raw = tokio::fs::read_to_string(&full).await.map_err(|e| LokiroError::Runtime(format!("failed to read conflicted file {}: {e}", full.display())))?;
            let Some(resolved) = resolve_conflict_markers_combined(&raw) else { return Ok(ConflictRoundOutcome::RetryNeeded { reason: format!("malformed conflict markers in {rel}") }); };
            tokio::fs::write(&full, resolved).await.map_err(|e| LokiroError::Runtime(format!("failed to write resolved file {}: {e}", full.display())))?;
        }
        self.post_party_msg(&self.incoming_task.id, self.incoming_agent_id, "incoming", "resolution", round, &format!("[Round {round} Local WIP Resolution] Incoming task '{}' ({}) combined local uncommitted changes and branch edits in [{joined}] with zero conflict markers.", self.incoming_task.title, self.incoming_agent_id)).await;
        Ok(ConflictRoundOutcome::ReadyToMerge { summary: format!("Local working-tree mock resolution completed in round {round} for [{joined}]") })
    }

    async fn run_live_local_wip_round(
        &self, in_party: &mut LiveConflictPartyContext, prep: &PreparedLocalWipConflict, round: u32, prior_feedback: Option<&str>, posted_local_advisory: &mut bool,
    ) -> LokiroResult<ConflictRoundOutcome> {
        if in_party.binding.provider == AgentProvider::Mock {
            return self.run_mock_local_wip_round(&prep.worktree_path, &prep.conflicted_paths, round).await;
        }
        if in_party.binding.adapter.is_none() {
            return Ok(ConflictRoundOutcome::Escalate { reason: in_party.binding.fallback_reason.clone().unwrap_or_else(|| "No live adapter available for incoming conflicting task".into()) });
        }
        let (ws_root, joined) = (&self.item.worktree.repo_root, prep.conflicted_paths.join(", "));
        if !*posted_local_advisory {
            let diff_block = if prep.local_diff_excerpt.trim().is_empty() {
                String::new()
            } else {
                format!("\n\nLocal Uncommitted Diff Excerpt:\n{}", truncate_utf8_bytes(&prep.local_diff_excerpt, CONFLICT_STEP_CONTEXT_MAX_BYTES * 2))
            };
            let advisory = format!(
                "[Local Uncommitted Changes Advisory] `{}` has uncommitted local edits colliding with branch `{}` in [{joined}]. Preserve BOTH the local uncommitted changes and the task branch changes when resolving.{}{}",
                ws_root.display(),
                self.item.worktree.branch,
                self.human_guidance.map(|g| format!("\nHuman Guidance: {g}")).unwrap_or_default(),
                diff_block,
            );
            post_conflict_channel_msg(&self.state.store, self.channel_id, "system", "Lokiro Local WIP Coordinator", SenderType::System, None, &advisory).await;
            *posted_local_advisory = true;
        }

        let (cache_key, in_key) = (Some(format!("lokiro:{}:conflict:{}", self.ws_id, self.conflict_id)), format!("conflict:{}:incoming", self.conflict_id));
        let (in_prior, in_cont, in_sys) = resolve_conflict_party_session(&self.state.store, self.ws_id, &self.item.run_id, &in_key, &self.incoming_task.id, in_party.binding.provider, in_party.binding.transport).await;
        let transcript_msgs = self.state.store.list_discussion_messages(self.channel_id, None, Some(50)).await.unwrap_or_default();
        let seen_ids: HashSet<&str> = in_prior.as_ref().map(|s| s.seen_message_ids.iter().map(String::as_str).collect()).unwrap_or_default();
        let mut updated_ids: Vec<String> = in_prior.as_ref().map(|s| s.seen_message_ids.clone()).unwrap_or_default();
        let delta_lines: Vec<String> = transcript_msgs.iter().filter(|m| !seen_ids.contains(m.id.as_str())).map(|m| {
            if !updated_ids.iter().any(|id| id == &m.id) { updated_ids.push(m.id.clone()); }
            format!("- [{}]: {}", m.sender_name, m.content)
        }).collect();
        let full_transcript = format_bounded_conflict_transcript(&transcript_msgs, CONFLICT_TRANSCRIPT_MAX_MESSAGES, CONFLICT_TRANSCRIPT_MAX_TOTAL_BYTES, CONFLICT_TRANSCRIPT_MAX_MSG_BYTES);
        let full_file_paths = prep.conflicted_paths.iter().map(|f| format!("- `{}`", prep.worktree_path.join(f).display())).collect::<Vec<_>>().join("\n");
        let effective_transcript = if in_prior.is_some() && round > 1 { if delta_lines.is_empty() { "(no new channel messages since prior round)".into() } else { delta_lines.join("\n") } } else { full_transcript.clone() };
        let build_resolve_prompt = |body: &str| format!(
            "You are Incoming Agent `{in_ag}` for task `{in_id}` ('{in_title}').\n\
             Your worktree `{wt_dir}` is an isolated merge worktree combining `{target}` + branch `{branch}` with 3-way conflict markers between `<<<<<<< local uncommitted changes` (uncommitted edits in `{ws_root}`) and `>>>>>>> branch {branch}` (your task's edits) in: {joined}.\n\
             Conflict Channel: `{ch_name}` (id `{ch_id}`)\n{fb_line}{guide_line}\n\n\
             ## Conflicted File Paths (Edit ONLY inside `{wt_dir}`)\n{full_file_paths}\n\n\
             ## Joint Conflict Channel Transcript\n{body}\n\n## Instructions\n\
             1. Edit ONLY the conflicted files listed above inside `{wt_dir}` to resolve every `<<<<<<<`, `=======`, and `>>>>>>>` marker while preserving BOTH the local uncommitted changes AND your task's changes. Do NOT edit files in `{ws_root}`.\n\
             2. Do NOT run `git commit`, `git checkout`, or `git merge --abort` — Lokiro will verify markers, fast-forward `{target}`, and apply the reconciled local edits atomically.\n\
             3. Complete the entire conflict resolution autonomously in a single turn. Do NOT pause to ask the user questions, request clarification, or wait for follow-up in chat.\n\
             4. Summarize the exact resolution applied.",
            in_ag = self.incoming_agent_id, in_id = self.incoming_task.id, in_title = self.incoming_task.title,
            wt_dir = prep.worktree_path.display(), ws_root = ws_root.display(), target = self.item.target_branch,
            branch = self.item.worktree.branch, ch_name = self.channel_name, ch_id = self.channel_id,
            fb_line = prior_feedback.map(|f| format!("Prior Round Feedback: {f}\n")).unwrap_or_default(),
            guide_line = self.human_guidance.map(|g| format!("Human Guidance: {g}\n")).unwrap_or_default(),
        );
        let in_spec = PartyTurnSpec {
            working_dir: &prep.worktree_path, step_id: format!("conflict-local-res-{}-r{round}", short_id(&self.incoming_task.id)), agent_id: self.incoming_agent_id,
            task: self.incoming_task, conflict_party_key: &in_key, conflict_cache_key: cache_key, prompt: build_resolve_prompt(&effective_transcript),
            fallback_body: Some(build_resolve_prompt(&full_transcript)), seen_msg_ids: Some(updated_ids),
        };
        let in_preferred = match self.run_party_turn(in_party, in_prior, in_cont, in_sys, in_spec).await {
            Ok(text) => text,
            Err(err) => return Ok(ConflictRoundOutcome::RetryNeeded { reason: format!("Incoming agent local-WIP conflict resolution turn failed: {err}") }),
        };
        let in_summary = if in_preferred.is_empty() { format!("Incoming agent resolved local working-tree conflicts in [{joined}].") } else { in_preferred };
        self.post_party_msg(&self.incoming_task.id, self.incoming_agent_id, "incoming", "resolution", round, &in_summary).await;

        let remaining = self.state.worktree_mgr.find_remaining_conflict_markers(&prep.worktree_path, &prep.conflicted_paths).await?;
        if !remaining.is_empty() {
            let reason = format!("Conflict markers still present in [{}] after round {round}", remaining.join(", "));
            post_conflict_channel_msg(&self.state.store, self.channel_id, "system", "Lokiro Merge Verifier", SenderType::System, None, &reason).await;
            return Ok(ConflictRoundOutcome::RetryNeeded { reason });
        }
        Ok(ConflictRoundOutcome::ReadyToMerge { summary: format!("Local working-tree resolution completed in round {round}: {in_summary}") })
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_live_round(
        &self, in_party: &mut LiveConflictPartyContext, mut cp_party: Option<&mut LiveConflictPartyContext>, details: &MergeConflictDetails,
        conflicted_paths: &[String], round: u32, prior_feedback: Option<&str>, advised_cp_task_ids: &mut HashSet<String>,
    ) -> LokiroResult<ConflictRoundOutcome> {
        if in_party.binding.provider == AgentProvider::Mock && cp_party.as_deref().is_none_or(|b| b.binding.provider == AgentProvider::Mock) { return self.run_mock_round(conflicted_paths, round).await; }
        if in_party.binding.adapter.is_none() { return Ok(ConflictRoundOutcome::Escalate { reason: in_party.binding.fallback_reason.clone().unwrap_or_else(|| "No live adapter available for incoming conflicting task".into()) }); }
        let (ws_root, joined) = (&self.item.worktree.repo_root, conflicted_paths.join(", "));
        let (cache_key, cp_key, in_key) = (Some(format!("lokiro:{}:conflict:{}", self.ws_id, self.conflict_id)), format!("conflict:{}:counterparty", self.conflict_id), format!("conflict:{}:incoming", self.conflict_id));

        // Phase 1: Counterparty Agent A advisory proposal (once per distinct counterparty task).
        if let (Some(cp_task), Some(cp_agent)) = (self.cp_task, self.cp_agent_id) && advised_cp_task_ids.insert(cp_task.id.clone()) {
            let synthesized = self.state.store.list_run_steps(&self.item.run_id).await.ok().and_then(|s| s.into_iter().find(|x| x.task_id == cp_task.id))
                .and_then(|st| synthesize_counterparty_advisory_from_step(cp_task, cp_agent, conflicted_paths, st.handoff_summary.as_deref(), st.diff_summary.as_deref(), self.human_guidance));
            if let Some(advisory) = synthesized {
                self.post_party_msg(&cp_task.id, cp_agent, "counterparty", "proposal", round, &advisory).await;
            } else if let Some(cp_ctx) = cp_party.as_deref_mut() && cp_ctx.binding.adapter.is_some() {
                let excerpts = details.conflicted_files.iter().map(|f| format!("### {}\n{}", f.path, f.conflict_excerpt)).collect::<Vec<_>>().join("\n\n");
                let prompt = format!(
                    "You are Counterparty Agent `{cp_agent}` for already-merged task `{cp_id}` ('{cp_title}').\n\
                     Incoming task `{in_id}` ('{in_title}', agent `{in_ag}`) hit a Git merge conflict on branch `{branch}` -> `{target}`.\n\
                     Conflict Channel: `{ch_name}` (id `{ch_id}`)\nConflicted Files: {joined}\n{guidance}\n\n\
                     ## Conflict Excerpts\n{excerpts}\n\n## Instructions (Read-Only Advisory)\n\
                     1. Do NOT modify files in `{ws_root}`.\n\
                     2. Explain the invariants, contracts, and lines from task '{cp_title}' that MUST be preserved when integrating '{in_title}'.",
                    cp_id = cp_task.id, cp_title = cp_task.title, in_id = self.incoming_task.id, in_title = self.incoming_task.title, in_ag = self.incoming_agent_id,
                    branch = self.item.worktree.branch, target = self.item.target_branch, ch_name = self.channel_name, ch_id = self.channel_id,
                    guidance = self.human_guidance.map(|g| format!("Human Guidance: {g}")).unwrap_or_default(), ws_root = ws_root.display(),
                );
                match self.run_counterparty_turn(cp_ctx, cp_task, cp_agent, &cp_key, cache_key.clone(), format!("conflict-cp-prop-{}-r{round}", short_id(&cp_task.id)), prompt).await {
                    Ok(p) => {
                        let msg = if p.is_empty() { format!("Counterparty '{}' provided merge invariants for [{joined}].", cp_task.title) } else { p };
                        self.post_party_msg(&cp_task.id, cp_agent, "counterparty", "proposal", round, &msg).await;
                    }
                    Err(err) => tracing::warn!(conflict_id = %self.conflict_id, error = %err, "counterparty proposal turn failed"),
                }
            }
        }

        // Phase 2: Incoming Agent B edits files inside isolated worktree with bounded transcript context.
        let (in_prior, in_cont, in_sys) = resolve_conflict_party_session(&self.state.store, self.ws_id, &self.item.run_id, &in_key, &self.incoming_task.id, in_party.binding.provider, in_party.binding.transport).await;
        let transcript_msgs = self.state.store.list_discussion_messages(self.channel_id, None, Some(50)).await.unwrap_or_default();
        let seen_ids: HashSet<&str> = in_prior.as_ref().map(|s| s.seen_message_ids.iter().map(String::as_str).collect()).unwrap_or_default();
        let mut updated_ids: Vec<String> = in_prior.as_ref().map(|s| s.seen_message_ids.clone()).unwrap_or_default();
        let delta_lines: Vec<String> = transcript_msgs.iter().filter(|m| !seen_ids.contains(m.id.as_str())).map(|m| {
            if !updated_ids.iter().any(|id| id == &m.id) { updated_ids.push(m.id.clone()); }
            format!("- [{}]: {}", m.sender_name, m.content)
        }).collect();
        let full_transcript = format_bounded_conflict_transcript(&transcript_msgs, CONFLICT_TRANSCRIPT_MAX_MESSAGES, CONFLICT_TRANSCRIPT_MAX_TOTAL_BYTES, CONFLICT_TRANSCRIPT_MAX_MSG_BYTES);
        let full_file_paths = conflicted_paths.iter().map(|f| format!("- `{}`", self.item.worktree.worktree_path.join(f).display())).collect::<Vec<_>>().join("\n");
        let effective_transcript = if in_prior.is_some() && round > 1 { if delta_lines.is_empty() { "(no new channel messages since prior round)".into() } else { delta_lines.join("\n") } } else { full_transcript.clone() };
        let build_resolve_prompt = |body: &str| format!(
            "You are Incoming Agent `{in_ag}` for task `{in_id}` ('{in_title}').\n\
             Your worktree `{wt_dir}` has an active merge from `{target}` with conflicts in: {joined}.\n\
             Conflict Channel: `{ch_name}` (id `{ch_id}`)\n{fb_line}{guide_line}\n\n\
             ## Conflicted File Paths (Edit ONLY inside `{wt_dir}`)\n{full_file_paths}\n\n\
             ## Joint Conflict Channel Transcript\n{body}\n\n## Instructions\n\
             1. Edit ONLY the conflicted files listed above inside `{wt_dir}` to resolve every `<<<<<<<`, `=======`, and `>>>>>>>` marker while preserving BOTH parties' changes. Do NOT edit files in `{ws_root}`.\n\
             2. Do NOT run `git commit` or `git merge --abort` — Lokiro will verify markers, run counterparty sign-off, commit, and merge.\n\
             3. Complete the entire conflict resolution autonomously in a single turn. Do NOT pause to ask the user questions, request clarification, or wait for follow-up in chat.\n\
             4. Summarize the exact resolution applied.",
            in_ag = self.incoming_agent_id, in_id = self.incoming_task.id, in_title = self.incoming_task.title, wt_dir = self.item.worktree.worktree_path.display(), ws_root = ws_root.display(),
            target = self.item.target_branch, ch_name = self.channel_name, ch_id = self.channel_id, fb_line = prior_feedback.map(|f| format!("Prior Round Feedback: {f}\n")).unwrap_or_default(),
            guide_line = self.human_guidance.map(|g| format!("Human Guidance: {g}\n")).unwrap_or_default(),
        );
        let in_spec = PartyTurnSpec {
            working_dir: &self.item.worktree.worktree_path, step_id: format!("conflict-in-res-{}-r{round}", short_id(&self.incoming_task.id)), agent_id: self.incoming_agent_id,
            task: self.incoming_task, conflict_party_key: &in_key, conflict_cache_key: cache_key.clone(), prompt: build_resolve_prompt(&effective_transcript),
            fallback_body: Some(build_resolve_prompt(&full_transcript)), seen_msg_ids: Some(updated_ids),
        };
        let in_preferred = match self.run_party_turn(in_party, in_prior, in_cont, in_sys, in_spec).await {
            Ok(text) => text,
            Err(err) => return Ok(ConflictRoundOutcome::RetryNeeded { reason: format!("Incoming agent conflict resolution turn failed: {err}") }),
        };
        let in_summary = if in_preferred.is_empty() { format!("Incoming agent resolved conflicts in [{joined}].") } else { in_preferred };
        self.post_party_msg(&self.incoming_task.id, self.incoming_agent_id, "incoming", "resolution", round, &in_summary).await;

        let remaining = self.state.worktree_mgr.find_remaining_conflict_markers(&self.item.worktree.worktree_path, conflicted_paths).await?;
        if !remaining.is_empty() {
            let reason = format!("Conflict markers still present in [{}] after round {round}", remaining.join(", "));
            post_conflict_channel_msg(&self.state.store, self.channel_id, "system", "Lokiro Merge Verifier", SenderType::System, None, &reason).await;
            return Ok(ConflictRoundOutcome::RetryNeeded { reason });
        }

        // Phase 3: Counterparty Agent A joint sign-off.
        if let (Some(cp_task), Some(cp_agent), Some(cp_ctx)) = (self.cp_task, self.cp_agent_id, cp_party) && cp_ctx.binding.adapter.is_some() {
            let diff_text = self.state.worktree_mgr.capture_conflict_resolution_diff(&self.item.worktree.worktree_path, &self.item.target_branch, conflicted_paths).await.unwrap_or_default();
            let prompt = format!(
                "You are Counterparty Agent `{cp_agent}` for task `{cp_id}` ('{cp_title}').\nIncoming Agent `{in_ag}` ('{in_title}') resolved the conflict in [{joined}].\n\
                 ## Proposed Resolution Diff against `{target}`\n```diff\n{diff_text}\n```\n\n## Instructions\n\
                 Verify that task '{cp_title}' changes and invariants are preserved without regressions. Do NOT modify files.\n\
                 Respond with JSON: {{\"approved\": true, \"feedback\": \"...\"}} or {{\"approved\": false, \"feedback\": \"...\"}}.",
                cp_id = cp_task.id, cp_title = cp_task.title, in_ag = self.incoming_agent_id, in_title = self.incoming_task.title, target = self.item.target_branch,
            );
            let signoff_text = match self.run_counterparty_turn(cp_ctx, cp_task, cp_agent, &cp_key, cache_key, format!("conflict-cp-sign-{}-r{round}", short_id(&cp_task.id)), prompt).await {
                Ok(text) => text,
                Err(err) => return Ok(ConflictRoundOutcome::RetryNeeded { reason: format!("Counterparty sign-off turn failed: {err}") }),
            };
            let (approved, feedback) = parse_conflict_signoff_verdict(&signoff_text);
            self.post_party_msg(&cp_task.id, cp_agent, "counterparty", "signoff", round, &signoff_text).await;
            if !approved { return Ok(ConflictRoundOutcome::RetryNeeded { reason: feedback }); }
        }
        Ok(ConflictRoundOutcome::ReadyToMerge { summary: format!("Joint live resolution approved in round {round}: {in_summary}") })
    }
}

pub(super) async fn finalize_worktree_merge_or_resolve_conflict(
    state: &AppState, item: &PendingWorktreeMerge, incoming_agent_hint: Option<&str>, approval: Option<&ApprovalRequest>, human_guidance: Option<&str>,
) -> LokiroResult<MergeFinalization> {
    let guard_key = AppState::conflict_guard_key(&item.run_id, &item.task_id);
    if !state.in_flight_conflicts.lock().await.insert(guard_key.clone()) { return Err(LokiroError::Conflict(format!("merge/conflict resolution already in flight for task '{}'", item.task_id))); }
    let result = finalize_worktree_merge_inner(state, item, incoming_agent_hint, approval, human_guidance).await;
    state.in_flight_conflicts.lock().await.remove(&guard_key);
    result
}

pub(super) async fn finalize_pending_merge_checked(
    state: &AppState, ws_id: &str, item: &PendingWorktreeMerge, agent_id: Option<&str>, approval: Option<&ApprovalRequest>, human_guidance: Option<&str>, log_label: Option<&str>,
) -> LokiroResult<MergeFinalization> {
    match finalize_worktree_merge_or_resolve_conflict(state, item, agent_id, approval, human_guidance).await {
        Ok(res) => Ok(res),
        Err(err) => {
            if !is_merge_already_in_flight_err(&err) { let _ = persist_pending_worktree_merge(&state.store, item).await; emit_worktree_merge_failed(state, ws_id, item, agent_id, &err.to_string()).await; }
            if let Some(label) = log_label { tracing::warn!(run_id = %item.run_id, task_id = %item.task_id, error = %err, "{label}"); }
            Err(err)
        }
    }
}

pub(super) async fn resolve_parent_merge_progress(store: &lokiro_store::Store, ws_id: &str, run_id: &str, task_id: &str, include_current_task: bool) -> ParentMergeProgress {
    let parent_task_id = store.get_task(task_id).await.ok().and_then(|t| t.parent_task_id);
    let Some(ref pid) = parent_task_id else { return ParentMergeProgress { parent_task_id: None, merged_child_count: usize::from(include_current_task), total_child_count: 0 }; };
    let all_tasks = store.list_tasks(ws_id, None).await.unwrap_or_default();
    let children: Vec<&TaskNode> = all_tasks.iter().filter(|t| t.parent_task_id.as_deref() == Some(pid.as_str()) && t.status != TaskStatus::Cancelled).collect();
    let merged_ids: HashSet<String> = store.list_latest_timeline(ws_id, Some(run_id), None, Some("worktree.merged"), Some(400)).await.unwrap_or_default().into_iter().filter_map(|ev| ev.task_id).collect();
    let merged_child_count = children.iter().filter(|c| if c.id == task_id { include_current_task } else { merged_ids.contains(&c.id) || (c.status == TaskStatus::Done && c.isolation_mode != IsolationMode::GitWorktree) }).count();
    ParentMergeProgress { parent_task_id, merged_child_count, total_child_count: children.len() }
}

async fn emit_merge_audit(state: &AppState, ws_id: &str, item: &PendingWorktreeMerge, agent_id: Option<&str>, event_type: &str, p: &ParentMergeProgress, mut payload: Value) {
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("parent_task_id".into(), json!(p.parent_task_id));
        obj.insert("merged_child_count".into(), json!(p.merged_child_count));
        obj.insert("total_child_count".into(), json!(p.total_child_count));
    }
    let _ = state.store.append_audit_event(ws_id, Some(&item.run_id), Some(&item.task_id), agent_id, event_type, "system", payload).await;
}

pub(super) async fn emit_worktree_merge_failed(state: &AppState, ws_id: &str, item: &PendingWorktreeMerge, agent_id: Option<&str>, err_msg: &str) {
    let p = resolve_parent_merge_progress(&state.store, ws_id, &item.run_id, &item.task_id, false).await;
    emit_merge_audit(state, ws_id, item, agent_id, "worktree.merge_failed", &p, json!({ "branch": item.worktree.branch, "target_branch": item.target_branch, "error": err_msg })).await;
}

pub(super) fn collect_rollup_child_task_ids(compiled_plan: &CompiledPlan, task: &TaskNode, all_tasks: &[TaskNode]) -> Vec<String> {
    let (mut ids, mut seen) = (Vec::new(), HashSet::new());
    for t in all_tasks { if t.parent_task_id.as_deref() == Some(task.id.as_str()) && t.status != TaskStatus::Cancelled && seen.insert(t.id.clone()) { ids.push(t.id.clone()); } }
    if let Some(entry) = compiled_plan.context_plan.iter().find(|c| c.task_id == task.id) {
        for uid in &entry.upstream_handoff_task_ids { if uid != &task.id && seen.insert(uid.clone()) { ids.push(uid.clone()); } }
    }
    ids
}

pub(super) fn is_known_leaf_in_plan(compiled_plan: &CompiledPlan, task_id: &str) -> bool {
    compiled_plan.leaf_task_ids.iter().any(|id| id == task_id) || compiled_plan.tasks.iter().find(|t| t.task_id == task_id).is_some_and(|t| t.is_leaf)
}
pub(super) fn is_parent_rollup_task(compiled_plan: &CompiledPlan, task: &TaskNode, all_tasks: &[TaskNode]) -> bool { !is_known_leaf_in_plan(compiled_plan, &task.id) && !collect_rollup_child_task_ids(compiled_plan, task, all_tasks).is_empty() }
pub(super) async fn is_task_actively_running(store: &lokiro_store::Store, task_id: &str) -> bool { store.get_task(task_id).await.is_ok_and(|t| matches!(t.status, TaskStatus::Claimed | TaskStatus::Running)) }

async fn merge_worktree_under_repo_lock(state: &AppState, item: &PendingWorktreeMerge) -> LokiroResult<MergeWorktreeOutcome> {
    let lock = state.repo_lock(item.worktree.repo_root.clone()).await;
    let _g = lock.lock().await;
    state.worktree_mgr.merge_worktree_to_base_detailed(&item.worktree.repo_root, &item.worktree.branch, &item.target_branch).await
}
async fn cleanup_worktree_under_repo_lock(state: &AppState, item: &PendingWorktreeMerge) -> LokiroResult<()> {
    let lock = state.repo_lock(item.worktree.repo_root.clone()).await;
    let _g = lock.lock().await;
    state.worktree_mgr.cleanup_worktree(&item.worktree.repo_root, &item.worktree.worktree_path, Some(&item.worktree.branch)).await
}

struct ConflictResolvedInfo<'a> { conflict_id: &'a str, channel_id: &'a str, cp_task_id: Option<&'a str>, cp_agent_id: Option<&'a str>, incoming_agent_id: &'a str, rounds: Option<u32>, merge_sha: &'a str, head_sha: Option<&'a str>, files: &'a [String], summary: &'a str }

async fn complete_conflict_merge_and_cleanup(state: &AppState, ws_id: &str, item: &PendingWorktreeMerge, info: ConflictResolvedInfo<'_>) -> LokiroResult<()> {
    let _ = state.store.update_worktree_merge_conflict_status(info.conflict_id, WorktreeConflictStatus::Resolved, info.rounds, Some(info.merge_sha), Some(info.summary), None).await;
    let p = resolve_parent_merge_progress(&state.store, ws_id, &item.run_id, &item.task_id, true).await;
    emit_merge_audit(state, ws_id, item, Some(info.incoming_agent_id), "worktree.merge_conflict_resolved", &p, json!({ "conflict_id": info.conflict_id, "conflict_channel_id": info.channel_id, "incoming_task_id": item.task_id, "incoming_agent_id": info.incoming_agent_id, "counterparty_task_id": info.cp_task_id, "counterparty_agent_id": info.cp_agent_id, "merge_sha": info.merge_sha, "rounds_attempted": info.rounds, "summary": info.summary })).await;
    let mut resolved_by = vec![info.incoming_agent_id.to_string()];
    if let Some(cpa) = info.cp_agent_id { resolved_by.push(cpa.to_string()); }
    emit_merged_and_cleanup(state, ws_id, item, info.merge_sha, info.head_sha, info.incoming_agent_id, info.files, Some(&resolved_by)).await
}

async fn init_conflict_party_ctx(state: &AppState, ws_id: &str, repo_root: &Path, run_id: &str, task: &TaskNode, run_override: Option<&OrchestratorModelOverride>) -> LiveConflictPartyContext {
    let mut binding = resolve_live_binding(state, ws_id, repo_root, task, run_override).await;
    if binding.adapter.is_none() && (task.preferred_provider.is_some() || task.metadata.get("connector_profile_id").is_some()) {
        let mut fallback_task = task.clone();
        fallback_task.preferred_provider = None;
        if let Some(obj) = fallback_task.metadata.as_object_mut() {
            obj.remove("connector_profile_id");
            obj.remove("runtime_hint");
        }
        let fallback_binding = resolve_live_binding(state, ws_id, repo_root, &fallback_task, run_override).await;
        if fallback_binding.adapter.is_some() {
            binding = fallback_binding;
        }
    }
    let (session_id, cache_key) = resolve_conflict_session_and_cache_key(state, ws_id, run_id, task, &binding).await;
    LiveConflictPartyContext { binding, session_id, cache_key }
}

#[allow(clippy::too_many_arguments)]
async fn persist_conflict_record(
    state: &AppState, conflict_id: &str, ws_id: &str, item: &PendingWorktreeMerge, incoming_agent_id: &str,
    cp_task_id: Option<&str>, cp_agent_id: Option<&str>, conflicted_paths: &[String], channel_id: &str,
    rounds_attempted: u32, created_at: chrono::DateTime<Utc>,
) -> LokiroResult<()> {
    state.store.upsert_worktree_merge_conflict(WorktreeMergeConflictRecord {
        id: conflict_id.to_string(), workspace_id: ws_id.to_string(), run_id: item.run_id.clone(), incoming_task_id: item.task_id.clone(), incoming_agent_id: Some(incoming_agent_id.to_string()),
        counterparty_task_id: cp_task_id.map(ToString::to_string), counterparty_agent_id: cp_agent_id.map(ToString::to_string), branch: item.worktree.branch.clone(), target_branch: item.target_branch.clone(),
        worktree_path: item.worktree.worktree_path.to_string_lossy().to_string(), conflicted_files: conflicted_paths.to_vec(), conflict_channel_id: Some(channel_id.to_string()),
        status: WorktreeConflictStatus::Resolving, rounds_attempted, resolved_merge_sha: None, resolution_summary: None, last_error: None,
        created_at, updated_at: Utc::now(), resolved_at: None,
    }).await?;
    Ok(())
}

async fn finalize_worktree_merge_inner(
    state: &AppState, item: &PendingWorktreeMerge, incoming_agent_hint: Option<&str>, approval: Option<&ApprovalRequest>, human_guidance: Option<&str>,
) -> LokiroResult<MergeFinalization> {
    let ws_id = if let Some(app) = approval { app.workspace_id.clone() } else { state.store.get_run(&item.run_id).await?.workspace_id };
    let incoming_agent_id = resolve_task_agent_id(&state.store, &ws_id, &item.run_id, &item.task_id, incoming_agent_hint).await.unwrap_or_else(|| format!("agent-{}", short_id(&item.task_id)));
    let p_before = resolve_parent_merge_progress(&state.store, &ws_id, &item.run_id, &item.task_id, false).await;
    let existing = state.store.list_worktree_merge_conflicts(&ws_id, Some(&item.run_id)).await.unwrap_or_default().into_iter().find(|c| c.incoming_task_id == item.task_id && c.status != WorktreeConflictStatus::Resolved);
    emit_merge_audit(state, &ws_id, item, Some(&incoming_agent_id), "worktree.merge_started", &p_before, json!({ "branch": item.worktree.branch, "target_branch": item.target_branch, "agent_id": incoming_agent_id })).await;

    let mut details = match merge_worktree_under_repo_lock(state, item).await? {
        MergeWorktreeOutcome::Merged { merge_sha, merged_files, branch_head_sha } => {
            if let Some(ref ex) = existing {
                let summary = format!("Resolved and merged cleanly into '{}' on retry ({})", item.target_branch, merge_sha);
                complete_conflict_merge_and_cleanup(state, &ws_id, item, ConflictResolvedInfo { conflict_id: &ex.id, channel_id: ex.conflict_channel_id.as_deref().unwrap_or(""), cp_task_id: ex.counterparty_task_id.as_deref(), cp_agent_id: ex.counterparty_agent_id.as_deref(), incoming_agent_id: &incoming_agent_id, rounds: Some(ex.rounds_attempted), merge_sha: &merge_sha, head_sha: branch_head_sha.as_deref(), files: &merged_files, summary: &summary }).await?;
            } else {
                emit_merged_and_cleanup(state, &ws_id, item, &merge_sha, branch_head_sha.as_deref(), &incoming_agent_id, &merged_files, None).await?;
            }
            return Ok(MergeFinalization::Merged { merge_sha });
        }
        MergeWorktreeOutcome::Conflict(d) => d,
    };

    // Repo lock is NOT held across conflict resolution or agent turns.
    let _conflict_permit = state.conflict_resolution_semaphore.acquire().await.map_err(|_| LokiroError::Internal("conflict resolution semaphore closed".into()))?;
    let _trim_guard = ConflictMemoryTrimGuard;

    let (mut cp_task_id, mut cp_agent_id) = if details.conflict_kind == MergeConflictKind::LocalWorkingTree {
        (None, None)
    } else {
        let cp_info = identify_conflicting_counterparty(&state.store, &ws_id, &item.run_id, &item.task_id, &details).await;
        (
            cp_info.as_ref().map(|(tid, _, _)| tid.clone()).or_else(|| existing.as_ref().and_then(|c| c.counterparty_task_id.clone())),
            cp_info.as_ref().and_then(|(_, aid, _)| aid.clone()).or_else(|| existing.as_ref().and_then(|c| c.counterparty_agent_id.clone())),
        )
    };
    let channel_name = if details.conflict_kind == MergeConflictKind::LocalWorkingTree {
        format!("conflict:{}+local", short_id(&item.task_id))
    } else {
        match cp_task_id.as_deref() { Some(cp) => format!("conflict:{}+{}", short_id(&item.task_id), short_id(cp)), None => format!("conflict:{}", short_id(&item.task_id)) }
    };
    let mut participants = vec![item.task_id.clone()];
    if let Some(ref cid) = cp_task_id { participants.push(cid.clone()); }
    let conflicted_paths: Vec<String> = details.conflicted_files.iter().map(|f| f.path.clone()).collect();
    let channel = state.store.ensure_conflict_channel(&ws_id, &item.run_id, &channel_name, &format!("Joint worktree merge conflict resolution for [{}]", conflicted_paths.join(", ")), participants, 40).await?;

    let (now, conflict_id, prior_rounds) = (Utc::now(), existing.as_ref().map(|c| c.id.clone()).unwrap_or_else(|| Uuid::new_v4().to_string()), existing.as_ref().map(|c| c.rounds_attempted).unwrap_or(0));
    let created_at = existing.as_ref().map(|c| c.created_at).unwrap_or(now);
    persist_conflict_record(state, &conflict_id, &ws_id, item, &incoming_agent_id, cp_task_id.as_deref(), cp_agent_id.as_deref(), &conflicted_paths, &channel.id, prior_rounds, created_at).await?;

    let kickoff_cp = if details.conflict_kind == MergeConflictKind::LocalWorkingTree { "local_working_tree" } else { cp_task_id.as_deref().unwrap_or("external") };
    let kickoff = format!("Worktree merge conflict detected merging `{}` into `{}` (kind: {:?}).\nIncoming: task `{}` (agent `{}`)\nCounterparty: `{}` (agent `{}`)\nConflicted files: {}{}", item.worktree.branch, item.target_branch, details.conflict_kind, item.task_id, incoming_agent_id, kickoff_cp, cp_agent_id.as_deref().unwrap_or("unknown"), conflicted_paths.join(", "), human_guidance.map(|g| format!("\nHuman Guidance: {g}")).unwrap_or_default());
    post_conflict_channel_msg(&state.store, &channel.id, "system", "Lokiro Merge Coordinator", SenderType::System, None, &kickoff).await;
    emit_merge_audit(state, &ws_id, item, Some(&incoming_agent_id), "worktree.merge_conflict", &p_before, json!({ "conflict_id": conflict_id, "conflict_channel_id": channel.id, "conflict_channel_name": channel.name, "conflict_kind": details.conflict_kind, "branch": item.worktree.branch, "target_branch": item.target_branch, "incoming_task_id": item.task_id, "incoming_agent_id": incoming_agent_id, "counterparty_task_id": cp_task_id, "counterparty_agent_id": cp_agent_id, "conflicted_files": conflicted_paths })).await;

    let incoming_task = state.store.get_task(&item.task_id).await?;
    let mut cp_task = match cp_task_id.as_deref() { Some(tid) => state.store.get_task(tid).await.ok(), None => None };
    let dispatch_mode = run_dispatch_mode(&state.store, &item.run_id).await;
    let run_ov = run_model_override(&state.store, &item.run_id).await;

    let (mut total_rounds, mut model_rounds, mut target_advance_retries) = (prior_rounds, 0u32, 0u32);
    let (mut last_err, mut prior_feedback) = (String::from("Joint conflict resolution did not complete"), None::<String>);
    let (mut wt_prepared, mut prepared_head, mut unmerged) = (false, None::<String>, Vec::new());
    let mut prepared_local: Option<PreparedLocalWipConflict> = None;
    let mut live_parties: Option<(LiveConflictPartyContext, Option<LiveConflictPartyContext>)> = None;
    let mut advised_cp_task_ids: HashSet<String> = HashSet::new();
    let mut posted_local_advisory = false;
    let max_total_iters = MAX_CONFLICT_RESOLUTION_ROUNDS + MAX_TARGET_ADVANCE_RETRIES;

    while model_rounds < MAX_CONFLICT_RESOLUTION_ROUNDS && (model_rounds + target_advance_retries) < max_total_iters {
        let round_num = model_rounds + 1;
        let current_paths: Vec<String> = details.conflicted_files.iter().map(|f| f.path.clone()).collect();
        if details.conflict_kind == MergeConflictKind::LocalWorkingTree {
            if wt_prepared {
                let _ = state.worktree_mgr.abort_worktree_merge(&item.worktree.worktree_path).await;
                wt_prepared = false;
                prepared_head = None;
            }
            if prepared_local.is_none() {
                let prep_outcome = {
                    let lock = state.repo_lock(item.worktree.repo_root.clone()).await;
                    let _g = lock.lock().await;
                    state.worktree_mgr.prepare_local_wip_conflict_worktree(&item.worktree.repo_root, &item.worktree.branch, &item.target_branch, &item.run_id, &item.task_id).await?
                };
                match prep_outcome {
                    LocalWipPrepOutcome::AlreadyMerged { merge_sha, branch_head_sha } => {
                        let summary = format!("Branch '{}' already merged into '{}' ({})", item.worktree.branch, item.target_branch, merge_sha);
                        complete_conflict_merge_and_cleanup(state, &ws_id, item, ConflictResolvedInfo { conflict_id: &conflict_id, channel_id: &channel.id, cp_task_id: cp_task_id.as_deref(), cp_agent_id: cp_agent_id.as_deref(), incoming_agent_id: &incoming_agent_id, rounds: Some(total_rounds), merge_sha: &merge_sha, head_sha: branch_head_sha.as_deref(), files: &[], summary: &summary }).await?;
                        return Ok(MergeFinalization::Merged { merge_sha });
                    }
                    LocalWipPrepOutcome::BranchConflict(branch_d) => {
                        details = branch_d;
                        let cp_info = identify_conflicting_counterparty(&state.store, &ws_id, &item.run_id, &item.task_id, &details).await;
                        let new_cp_tid = cp_info.as_ref().map(|(tid, _, _)| tid.clone());
                        let new_cp_aid = cp_info.as_ref().and_then(|(_, aid, _)| aid.clone());
                        if new_cp_tid != cp_task_id {
                            cp_task_id = new_cp_tid;
                            cp_agent_id = new_cp_aid;
                            cp_task = match cp_task_id.as_deref() { Some(tid) => state.store.get_task(tid).await.ok(), None => None };
                            if let Some((_, ref mut cp_p)) = live_parties {
                                *cp_p = match cp_task.as_ref() { Some(t) => Some(init_conflict_party_ctx(state, &ws_id, &item.worktree.repo_root, &item.run_id, t, run_ov.as_ref()).await), None => None };
                            }
                        }
                        let new_paths: Vec<String> = details.conflicted_files.iter().map(|f| f.path.clone()).collect();
                        let _ = persist_conflict_record(state, &conflict_id, &ws_id, item, &incoming_agent_id, cp_task_id.as_deref(), cp_agent_id.as_deref(), &new_paths, &channel.id, total_rounds, created_at).await;
                        target_advance_retries += 1;
                        continue;
                    }
                    LocalWipPrepOutcome::Prepared(prep) => {
                        prepared_local = Some(prep);
                    }
                }
            }

            let prep_ref = prepared_local.as_ref().expect("prepared_local set above");
            total_rounds += 1;
            let round_outcome = if prep_ref.conflicted_paths.is_empty() {
                ConflictRoundOutcome::ReadyToMerge { summary: format!("Auto-merged local working-tree edits cleanly for [{}]", prep_ref.colliding_paths.join(", ")) }
            } else {
                let session = ConflictSession { state, ws_id: &ws_id, item, conflict_id: &conflict_id, channel_id: &channel.id, channel_name: &channel.name, incoming_task: &incoming_task, incoming_agent_id: &incoming_agent_id, cp_task: None, cp_agent_id: None, human_guidance };
                if dispatch_mode == RunDispatchMode::Mock {
                    session.run_mock_local_wip_round(&prep_ref.worktree_path, &prep_ref.conflicted_paths, round_num).await.unwrap_or_else(|e| ConflictRoundOutcome::Escalate { reason: e.to_string() })
                } else {
                    if live_parties.is_none() {
                        let in_ctx = init_conflict_party_ctx(state, &ws_id, &item.worktree.repo_root, &item.run_id, &incoming_task, run_ov.as_ref()).await;
                        live_parties = Some((in_ctx, None));
                    }
                    let (in_p, _) = live_parties.as_mut().expect("initialized above");
                    session.run_live_local_wip_round(in_p, prep_ref, round_num, prior_feedback.as_deref(), &mut posted_local_advisory).await.unwrap_or_else(|e| ConflictRoundOutcome::Escalate { reason: e.to_string() })
                }
            };

            match round_outcome {
                ConflictRoundOutcome::ReadyToMerge { summary } => {
                    let apply_outcome = {
                        let lock = state.repo_lock(item.worktree.repo_root.clone()).await;
                        let _g = lock.lock().await;
                        state.worktree_mgr.apply_resolved_local_wip_conflict(prep_ref).await?
                    };
                    match apply_outcome {
                        LocalWipApplyOutcome::Merged { merge_sha, merged_files, branch_head_sha } => {
                            let _ = prepared_local.take();
                            complete_conflict_merge_and_cleanup(state, &ws_id, item, ConflictResolvedInfo { conflict_id: &conflict_id, channel_id: &channel.id, cp_task_id: None, cp_agent_id: None, incoming_agent_id: &incoming_agent_id, rounds: Some(total_rounds), merge_sha: &merge_sha, head_sha: branch_head_sha.as_deref(), files: &merged_files, summary: &summary }).await?;
                            return Ok(MergeFinalization::Merged { merge_sha });
                        }
                        LocalWipApplyOutcome::StaleTargetHead { expected, actual } => {
                            let stale_wt = prepared_local.take().expect("prepared_local present");
                            let _ = state.worktree_mgr.cleanup_local_wip_conflict_worktree(&item.worktree.repo_root, &stale_wt.worktree_path).await;
                            target_advance_retries += 1;
                            last_err = format!("Target branch '{}' advanced during local-WIP resolution ({expected} -> {}); re-evaluating", item.target_branch, actual.as_deref().unwrap_or("unknown"));
                            prior_feedback = Some(last_err.clone());
                            match merge_worktree_under_repo_lock(state, item).await? {
                                MergeWorktreeOutcome::Merged { merge_sha, merged_files, branch_head_sha } => {
                                    complete_conflict_merge_and_cleanup(state, &ws_id, item, ConflictResolvedInfo { conflict_id: &conflict_id, channel_id: &channel.id, cp_task_id: None, cp_agent_id: None, incoming_agent_id: &incoming_agent_id, rounds: Some(total_rounds), merge_sha: &merge_sha, head_sha: branch_head_sha.as_deref(), files: &merged_files, summary: &summary }).await?;
                                    return Ok(MergeFinalization::Merged { merge_sha });
                                }
                                MergeWorktreeOutcome::Conflict(next_d) => {
                                    details = next_d;
                                    if details.conflict_kind == MergeConflictKind::BranchConflict {
                                        let cp_info = identify_conflicting_counterparty(&state.store, &ws_id, &item.run_id, &item.task_id, &details).await;
                                        let new_cp_tid = cp_info.as_ref().map(|(tid, _, _)| tid.clone());
                                        let new_cp_aid = cp_info.as_ref().and_then(|(_, aid, _)| aid.clone());
                                        if new_cp_tid != cp_task_id {
                                            cp_task_id = new_cp_tid;
                                            cp_agent_id = new_cp_aid;
                                            cp_task = match cp_task_id.as_deref() { Some(tid) => state.store.get_task(tid).await.ok(), None => None };
                                            if let Some((_, ref mut cp_p)) = live_parties {
                                                *cp_p = match cp_task.as_ref() { Some(t) => Some(init_conflict_party_ctx(state, &ws_id, &item.worktree.repo_root, &item.run_id, t, run_ov.as_ref()).await), None => None };
                                            }
                                        }
                                    }
                                    let new_paths: Vec<String> = details.conflicted_files.iter().map(|f| f.path.clone()).collect();
                                    let _ = persist_conflict_record(state, &conflict_id, &ws_id, item, &incoming_agent_id, cp_task_id.as_deref(), cp_agent_id.as_deref(), &new_paths, &channel.id, total_rounds, created_at).await;
                                }
                            }
                        }
                        LocalWipApplyOutcome::LocalFilesChanged { changed_paths } => {
                            let stale_wt = prepared_local.take().expect("prepared_local present");
                            let _ = state.worktree_mgr.cleanup_local_wip_conflict_worktree(&item.worktree.repo_root, &stale_wt.worktree_path).await;
                            target_advance_retries += 1;
                            last_err = format!("Local uncommitted files changed during resolution [{}]; re-preparing", changed_paths.join(", "));
                            prior_feedback = Some(last_err.clone());
                            match merge_worktree_under_repo_lock(state, item).await? {
                                MergeWorktreeOutcome::Merged { merge_sha, merged_files, branch_head_sha } => {
                                    complete_conflict_merge_and_cleanup(state, &ws_id, item, ConflictResolvedInfo { conflict_id: &conflict_id, channel_id: &channel.id, cp_task_id: None, cp_agent_id: None, incoming_agent_id: &incoming_agent_id, rounds: Some(total_rounds), merge_sha: &merge_sha, head_sha: branch_head_sha.as_deref(), files: &merged_files, summary: &summary }).await?;
                                    return Ok(MergeFinalization::Merged { merge_sha });
                                }
                                MergeWorktreeOutcome::Conflict(next_d) => {
                                    details = next_d;
                                    let new_paths: Vec<String> = details.conflicted_files.iter().map(|f| f.path.clone()).collect();
                                    let _ = persist_conflict_record(state, &conflict_id, &ws_id, item, &incoming_agent_id, cp_task_id.as_deref(), cp_agent_id.as_deref(), &new_paths, &channel.id, total_rounds, created_at).await;
                                }
                            }
                        }
                    }
                }
                ConflictRoundOutcome::RetryNeeded { reason } => {
                    model_rounds += 1;
                    last_err = reason.clone();
                    prior_feedback = Some(reason);
                }
                ConflictRoundOutcome::Escalate { reason } => {
                    if let Some(stale_wt) = prepared_local.take() {
                        let _ = state.worktree_mgr.cleanup_local_wip_conflict_worktree(&item.worktree.repo_root, &stale_wt.worktree_path).await;
                    }
                    last_err = reason;
                    break;
                }
            }
            continue;
        }

        // BranchConflict flow
        if let Some(stale_wt) = prepared_local.take() {
            let _ = state.worktree_mgr.cleanup_local_wip_conflict_worktree(&item.worktree.repo_root, &stale_wt.worktree_path).await;
        }
        total_rounds += 1;
        let cur_head = resolve_git_branch_head_sha(&item.worktree.repo_root, &item.target_branch).await;
        if !(wt_prepared && prepared_head.is_some() && prepared_head == cur_head && !unmerged.is_empty()) {
            unmerged = state.worktree_mgr.prepare_conflict_resolution_worktree(&item.worktree.worktree_path, &item.target_branch).await?;
            prepared_head = resolve_git_branch_head_sha(&item.worktree.repo_root, &item.target_branch).await;
            wt_prepared = true;
        }
        let session = ConflictSession { state, ws_id: &ws_id, item, conflict_id: &conflict_id, channel_id: &channel.id, channel_name: &channel.name, incoming_task: &incoming_task, incoming_agent_id: &incoming_agent_id, cp_task: cp_task.as_ref(), cp_agent_id: cp_agent_id.as_deref(), human_guidance };
        let round_outcome = if unmerged.is_empty() {
            ConflictRoundOutcome::ReadyToMerge { summary: format!("Merged '{}' cleanly inside worktree during round {round_num}", item.target_branch) }
        } else if dispatch_mode == RunDispatchMode::Mock {
            session.run_mock_round(&unmerged, round_num).await.unwrap_or_else(|e| ConflictRoundOutcome::Escalate { reason: e.to_string() })
        } else {
            if live_parties.is_none() {
                let in_ctx = init_conflict_party_ctx(state, &ws_id, &item.worktree.repo_root, &item.run_id, &incoming_task, run_ov.as_ref()).await;
                let cp_ctx = match cp_task.as_ref() { Some(t) => Some(init_conflict_party_ctx(state, &ws_id, &item.worktree.repo_root, &item.run_id, t, run_ov.as_ref()).await), None => None };
                live_parties = Some((in_ctx, cp_ctx));
            }
            let (in_p, cp_p) = live_parties.as_mut().expect("initialized above");
            if cp_p.is_none() && let Some(t) = cp_task.as_ref() {
                *cp_p = Some(init_conflict_party_ctx(state, &ws_id, &item.worktree.repo_root, &item.run_id, t, run_ov.as_ref()).await);
            }
            session.run_live_round(in_p, cp_p.as_mut(), &details, &unmerged, round_num, prior_feedback.as_deref(), &mut advised_cp_task_ids).await.unwrap_or_else(|e| ConflictRoundOutcome::Escalate { reason: e.to_string() })
        };

        match round_outcome {
            ConflictRoundOutcome::ReadyToMerge { summary } => {
                let msg = format!("lokiro({}): resolve merge conflict with {}", short_id(&item.task_id), cp_task_id.as_deref().map(short_id).unwrap_or_else(|| item.target_branch.clone()));
                state.worktree_mgr.commit_conflict_resolution(&item.worktree.worktree_path, &msg).await?;
                (wt_prepared, prepared_head) = (false, None);
                match merge_worktree_under_repo_lock(state, item).await? {
                    MergeWorktreeOutcome::Merged { merge_sha, merged_files, branch_head_sha } => {
                        complete_conflict_merge_and_cleanup(state, &ws_id, item, ConflictResolvedInfo { conflict_id: &conflict_id, channel_id: &channel.id, cp_task_id: cp_task_id.as_deref(), cp_agent_id: cp_agent_id.as_deref(), incoming_agent_id: &incoming_agent_id, rounds: Some(total_rounds), merge_sha: &merge_sha, head_sha: branch_head_sha.as_deref(), files: &merged_files, summary: &summary }).await?;
                        return Ok(MergeFinalization::Merged { merge_sha });
                    }
                    MergeWorktreeOutcome::Conflict(next_d) => {
                        details = next_d;
                        target_advance_retries += 1;
                        if details.conflict_kind == MergeConflictKind::BranchConflict {
                            let cp_info = identify_conflicting_counterparty(&state.store, &ws_id, &item.run_id, &item.task_id, &details).await;
                            let new_cp_tid = cp_info.as_ref().map(|(tid, _, _)| tid.clone());
                            let new_cp_aid = cp_info.as_ref().and_then(|(_, aid, _)| aid.clone());
                            if new_cp_tid != cp_task_id {
                                cp_task_id = new_cp_tid;
                                cp_agent_id = new_cp_aid;
                                cp_task = match cp_task_id.as_deref() { Some(tid) => state.store.get_task(tid).await.ok(), None => None };
                                if let Some((_, ref mut cp_p)) = live_parties {
                                    *cp_p = match cp_task.as_ref() { Some(t) => Some(init_conflict_party_ctx(state, &ws_id, &item.worktree.repo_root, &item.run_id, t, run_ov.as_ref()).await), None => None };
                                }
                            }
                            last_err = format!("Target branch '{}' advanced while merging; re-resolving [{}]", item.target_branch, current_paths.join(", "));
                        } else {
                            cp_task_id = None;
                            cp_agent_id = None;
                            cp_task = None;
                            last_err = format!("Branch conflict resolved; reconciling with local uncommitted edits on '{}'", item.target_branch);
                        }
                        let new_paths: Vec<String> = details.conflicted_files.iter().map(|f| f.path.clone()).collect();
                        let _ = persist_conflict_record(state, &conflict_id, &ws_id, item, &incoming_agent_id, cp_task_id.as_deref(), cp_agent_id.as_deref(), &new_paths, &channel.id, total_rounds, created_at).await;
                        prior_feedback = Some(last_err.clone());
                    }
                }
            }
            ConflictRoundOutcome::RetryNeeded { reason } => { model_rounds += 1; last_err = reason.clone(); prior_feedback = Some(reason); }
            ConflictRoundOutcome::Escalate { reason } => { if wt_prepared { let _ = state.worktree_mgr.abort_worktree_merge(&item.worktree.worktree_path).await; wt_prepared = false; } last_err = reason; break; }
        }
    }

    if wt_prepared { let _ = state.worktree_mgr.abort_worktree_merge(&item.worktree.worktree_path).await; }
    if let Some(stale_wt) = prepared_local.take() {
        let _ = state.worktree_mgr.cleanup_local_wip_conflict_worktree(&item.worktree.repo_root, &stale_wt.worktree_path).await;
    }
    let _ = persist_pending_worktree_merge(&state.store, item).await;
    let _ = state.store.update_worktree_merge_conflict_status(&conflict_id, WorktreeConflictStatus::Escalated, Some(total_rounds), None, None, Some(&last_err)).await;
    let escalated_paths: Vec<String> = details.conflicted_files.iter().map(|f| f.path.clone()).collect();
    let app = state.store.create_approval(ApprovalRequest {
        id: Uuid::new_v4().to_string(), workspace_id: ws_id.clone(), run_id: Some(item.run_id.clone()), task_id: Some(item.task_id.clone()), agent_id: Some(incoming_agent_id.clone()),
        kind: ApprovalKind::FileConflictOverride, title: format!("Worktree Merge Conflict: {}", incoming_task.title),
        description: format!("Joint two-agent conflict resolution could not auto-merge '{}' into '{}' ({last_err}). Inspect channel '{}' and approve/retry.", item.worktree.branch, item.target_branch, channel.name),
        payload: json!({ "conflict_id": conflict_id, "conflict_channel_id": channel.id, "conflict_channel_name": channel.name, "conflicted_files": escalated_paths, "incoming_task_id": item.task_id, "incoming_agent_id": incoming_agent_id, "counterparty_task_id": cp_task_id, "counterparty_agent_id": cp_agent_id, "worktree_path": item.worktree.worktree_path.to_string_lossy(), "branch": item.worktree.branch, "target_branch": item.target_branch, "error": last_err }),
        status: ApprovalStatus::Pending, decided_by: None, decision_note: None, created_at: Utc::now(), decided_at: None,
    }).await?;
    let p_esc = resolve_parent_merge_progress(&state.store, &ws_id, &item.run_id, &item.task_id, false).await;
    emit_merge_audit(state, &ws_id, item, Some(&incoming_agent_id), "worktree.merge_conflict_escalated", &p_esc, json!({ "conflict_id": conflict_id, "approval_id": app.id, "conflict_channel_id": channel.id, "conflicted_files": escalated_paths, "error": last_err })).await;
    Ok(MergeFinalization::Escalated { conflict_id, approval_id: app.id })
}

#[allow(clippy::too_many_arguments)]
async fn emit_merged_and_cleanup(
    state: &AppState, ws_id: &str, item: &PendingWorktreeMerge, merge_sha: &str, head_sha: Option<&str>, agent_id: &str, changed_files: &[String], conflict_resolved_by: Option<&[String]>,
) -> LokiroResult<()> {
    let p = resolve_parent_merge_progress(&state.store, ws_id, &item.run_id, &item.task_id, true).await;
    let mut payload = json!({ "branch": item.worktree.branch, "target_branch": item.target_branch, "merge_sha": merge_sha, "head_sha": head_sha, "agent_id": agent_id, "changed_files": changed_files });
    if let Some(parties) = conflict_resolved_by && let Some(obj) = payload.as_object_mut() { obj.insert("conflict_resolved_by".into(), json!(parties)); }
    let _ = take_pending_worktree_merge_item(&state.store, &item.run_id, &item.task_id).await;
    emit_merge_audit(state, ws_id, item, Some(agent_id), "worktree.merged", &p, payload).await;
    match cleanup_worktree_under_repo_lock(state, item).await {
        Ok(()) => { let _ = state.store.append_audit_event(ws_id, Some(&item.run_id), Some(&item.task_id), Some(agent_id), "worktree.removed", "system", json!({ "branch": item.worktree.branch, "parent_task_id": p.parent_task_id, "worktree_path": item.worktree.worktree_path.to_string_lossy() })).await; }
        Err(err) => tracing::warn!(run_id = %item.run_id, task_id = %item.task_id, error = %err, "post-merge worktree cleanup failed after branch was already merged"),
    }
    Ok(())
}

pub(super) async fn retry_conflict_resolution(state: &AppState, conflict_id: &str, human_guidance: Option<&str>) -> LokiroResult<Option<MergeFinalization>> {
    let rec = state.store.get_worktree_merge_conflict(conflict_id).await?;
    if rec.status == WorktreeConflictStatus::Resolved { return Ok(None); }
    let ws = state.store.get_workspace(&rec.workspace_id).await?;
    let pending = peek_pending_worktree_merge_item(&state.store, &rec.run_id, &rec.incoming_task_id).await.unwrap_or_else(|| PendingWorktreeMerge {
        worktree: WorktreeInfo { repo_root: PathBuf::from(&ws.root_path), worktree_path: PathBuf::from(&rec.worktree_path), branch: rec.branch.clone(), base_ref: rec.target_branch.clone() },
        target_branch: rec.target_branch.clone(), run_id: rec.run_id.clone(), task_id: rec.incoming_task_id.clone(),
    });
    let outcome = finalize_pending_merge_checked(state, &rec.workspace_id, &pending, rec.incoming_agent_id.as_deref(), None, human_guidance, None).await?;
    if matches!(outcome, MergeFinalization::Merged { .. }) {
        for app in state.store.list_approvals(&rec.workspace_id, Some(ApprovalStatus::Pending)).await.unwrap_or_default() {
            if app.kind == ApprovalKind::FileConflictOverride && app.payload.get("conflict_id").and_then(Value::as_str) == Some(conflict_id) {
                let _ = state.mark_approval_handled(&app.id).await;
                let _ = state.store.resolve_approval_with_options(&app.id, true, "system:conflict_retry", human_guidance.or(Some("Auto-resolved after worktree conflict merge succeeded")), false).await;
            }
        }
        advance_and_dispatch_run(state, &rec.workspace_id, &rec.run_id).await;
    }
    Ok(Some(outcome))
}

pub(super) async fn cleanup_worktree_only(state: &AppState, item: &PendingWorktreeMerge) -> LokiroResult<()> {
    let _ = take_pending_worktree_merge_item(&state.store, &item.run_id, &item.task_id).await;
    cleanup_worktree_under_repo_lock(state, item).await?;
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
