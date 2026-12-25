use super::*;

#[derive(Debug, Serialize)]
pub(super) struct WorkspaceContextResponse { docs: Vec<MasterContextDoc>, proposals: Vec<ContextPatchProposal> }
pub(super) async fn get_workspace_context(State(s): State<AppState>, AxumPath(id): AxumPath<String>) -> ApiResult<Json<WorkspaceContextResponse>> {
    let _ = s.store.get_workspace(&id).await?;
    let (docs, proposals) = tokio::try_join!(s.store.list_context_docs(&id), s.store.list_context_proposals(&id, None))?;
    Ok(Json(WorkspaceContextResponse { docs, proposals }))
}

#[derive(Debug, Deserialize)]
pub(super) struct TaskContextPacketQuery { run_id: Option<String>, token_budget: Option<usize> }
#[derive(Debug, Serialize)]
pub(super) struct TaskContextPacketPreviewResponse {
    packet: lokiro_core::ContextPacket, stable_prefix: String, volatile_delta: String,
    stable_prefix_tokens: usize, volatile_delta_tokens: usize, default_token_budget: usize,
}
pub(super) async fn get_task_context_packet(State(s): State<AppState>, AxumPath(tid): AxumPath<String>, Query(q): Query<TaskContextPacketQuery>) -> ApiResult<Json<TaskContextPacketPreviewResponse>> {
    let task = s.store.get_task(&tid).await?;
    let packet = lokiro_mcp::resources::assemble_context_packet(&s.store, &task.workspace_id, &tid, q.run_id.as_deref(), q.token_budget).await?;
    let (stable_prefix, volatile_delta) = lokiro_core::render_layered_context_sections(&packet);
    Ok(Json(TaskContextPacketPreviewResponse {
        stable_prefix_tokens: lokiro_core::estimate_tokens(&stable_prefix), volatile_delta_tokens: lokiro_core::estimate_tokens(&volatile_delta),
        packet, stable_prefix, volatile_delta, default_token_budget: lokiro_core::DEFAULT_CONTEXT_TOKEN_BUDGET,
    }))
}

#[derive(Debug, Serialize)]
pub(super) struct WorkspaceArchMapResponse {
    workspace_id: String, arch_map: String, arch_map_tokens: usize, has_pinned_architecture_doc: bool,
    pinned_docs_tokens: usize, total_docs_tokens: usize, default_token_budget: usize,
}
pub(super) async fn get_workspace_arch_map(State(s): State<AppState>, AxumPath(id): AxumPath<String>) -> ApiResult<Json<WorkspaceArchMapResponse>> {
    let ws = s.store.get_workspace(&id).await?;
    let resolved = resolve_local_workspace_root_path(&ws.root_path);
    let root_buf = PathBuf::from(if resolved.is_empty() { ws.root_path.clone() } else { resolved });
    let arch_map = tokio::task::spawn_blocking(move || orchestrator::build_or_get_workspace_arch_map(&root_buf))
        .await.map_err(|e| LokiroError::Internal(format!("workspace arch-map task failed: {e}")))?;
    let (mut pinned_docs_tokens, mut total_docs_tokens, mut has_pinned_architecture_doc) = (0usize, 0usize, false);
    for d in &s.store.list_context_docs(&id).await? {
        let tok = lokiro_core::estimate_tokens(&d.title) + lokiro_core::estimate_tokens(&d.content);
        total_docs_tokens += tok;
        if d.pinned {
            pinned_docs_tokens += tok;
            let (slug, title) = (d.slug.to_ascii_lowercase(), d.title.to_ascii_lowercase());
            has_pinned_architecture_doc |= ["arch", "map", "index", "overview"].iter().any(|k| slug.contains(k))
                || ["architecture", "hot-file", "codebase map"].iter().any(|k| title.contains(k));
        }
    }
    Ok(Json(WorkspaceArchMapResponse {
        workspace_id: id, arch_map_tokens: lokiro_core::estimate_tokens(&arch_map), arch_map,
        has_pinned_architecture_doc, pinned_docs_tokens, total_docs_tokens, default_token_budget: lokiro_core::DEFAULT_CONTEXT_TOKEN_BUDGET,
    }))
}

#[derive(Debug, Deserialize)]
pub(super) struct CreateContextDocRequest { slug: String, title: String, content: String, #[serde(default)] pinned: bool, #[serde(default)] tags: Vec<String>, updated_by: Option<String>, summary: Option<String> }
pub(super) async fn create_context_doc(State(s): State<AppState>, AxumPath(id): AxumPath<String>, Json(req): Json<CreateContextDocRequest>) -> ApiResult<(StatusCode, Json<MasterContextDoc>)> {
    let _ = s.store.get_workspace(&id).await?;
    let (slug, now) = (require_nonempty(&req.slug, "context doc slug must not be empty")?.to_string(), Utc::now());
    let doc = MasterContextDoc {
        id: Uuid::new_v4().to_string(), workspace_id: id, slug, title: req.title, content: req.content, version: 1,
        pinned: req.pinned, tags: req.tags, updated_by: req.updated_by.unwrap_or_else(|| "human_director".to_string()), created_at: now, updated_at: now,
    };
    Ok((StatusCode::CREATED, Json(s.store.create_context_doc(doc, req.summary.as_deref().unwrap_or("initial revision")).await?)))
}
pub(super) async fn get_context_doc(State(s): State<AppState>, AxumPath(doc_id): AxumPath<String>) -> ApiResult<Json<MasterContextDoc>> { Ok(Json(s.store.get_context_doc(&doc_id).await?)) }

#[derive(Debug, Deserialize)]
pub(super) struct UpdateContextDocRequest {
    title: Option<String>, content: Option<String>, pinned: Option<bool>, tags: Option<Vec<String>>,
    expected_version: Option<i64>, base_version: Option<i64>, summary: Option<String>, updated_by: Option<String>,
}
pub(super) async fn update_context_doc(State(s): State<AppState>, AxumPath(doc_id): AxumPath<String>, Json(req): Json<UpdateContextDocRequest>) -> ApiResult<Json<MasterContextDoc>> {
    let (existing, base_ver) = (s.store.get_context_doc(&doc_id).await?, req.base_version.or(req.expected_version));
    if let Some(exp) = base_ver && existing.version != exp {
        return Err(LokiroError::Conflict(format!("context doc '{doc_id}' version mismatch: expected {exp}, current {}", existing.version)).into());
    }
    if req.title.is_some() || req.pinned.is_some() || req.tags.is_some() {
        s.store.update_context_doc_metadata(&doc_id, req.title.as_deref(), req.pinned, req.tags).await?;
    }
    if let Some(content) = req.content {
        let (updated, _) = s.store.apply_context_revision(
            &doc_id, base_ver.unwrap_or(existing.version), &content,
            req.summary.as_deref().unwrap_or("updated via API"), req.updated_by.as_deref().unwrap_or("human_director"), None,
        ).await?;
        return Ok(Json(updated));
    }
    Ok(Json(s.store.get_context_doc(&doc_id).await?))
}
pub(super) async fn list_context_revisions(State(s): State<AppState>, AxumPath(doc_id): AxumPath<String>) -> ApiResult<Json<Vec<MasterContextRevision>>> {
    let _ = s.store.get_context_doc(&doc_id).await?; Ok(Json(s.store.list_context_revisions(&doc_id).await?))
}

#[derive(Debug, Deserialize)]
pub(super) struct ProposalFilterQuery { status: Option<PatchStatus> }
pub(super) async fn list_context_proposals(State(s): State<AppState>, AxumPath(id): AxumPath<String>, Query(q): Query<ProposalFilterQuery>) -> ApiResult<Json<Vec<ContextPatchProposal>>> {
    let _ = s.store.get_workspace(&id).await?; Ok(Json(s.store.list_context_proposals(&id, q.status).await?))
}
#[derive(Debug, Deserialize)]
pub(super) struct ProposeContextPatchRequest { doc_id: String, base_version: i64, proposed_content: String, diff_summary: String, rationale: String, proposer_agent_id: Option<String>, task_id: Option<String> }
pub(super) async fn propose_context_patch(State(s): State<AppState>, AxumPath(id): AxumPath<String>, Json(req): Json<ProposeContextPatchRequest>) -> ApiResult<(StatusCode, Json<Value>)> {
    let _ = s.store.get_workspace(&id).await?;
    let (proposal, approval) = s.store.propose_context_patch(&id, &req.doc_id, req.base_version, &req.proposed_content, &req.diff_summary, &req.rationale, req.proposer_agent_id.as_deref(), req.task_id.as_deref()).await?;
    Ok((StatusCode::CREATED, Json(json!({ "proposal": proposal, "approval": approval }))))
}

#[derive(Debug, Deserialize)]
pub(super) struct ResolvePatchProposalRequest { decision: Option<String>, approve: Option<bool>, reviewed_by: Option<String>, review_comment: Option<String> }
fn parse_decision(decision: Option<&str>, approve: Option<bool>) -> ApiResult<bool> {
    if let Some(b) = approve { return Ok(b); }
    match decision.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("approved" | "approve" | "accept") => Ok(true), Some("rejected" | "reject" | "decline") => Ok(false),
        Some(other) => Err(LokiroError::Validation(format!("invalid decision '{other}'; expected 'approved' or 'rejected'")).into()),
        None => Err(LokiroError::Validation("missing 'decision' field".into()).into()),
    }
}
pub(super) async fn resolve_context_proposal(State(s): State<AppState>, AxumPath(pid): AxumPath<String>, Json(req): Json<ResolvePatchProposalRequest>) -> ApiResult<Json<ContextPatchProposal>> {
    let (approve, reviewer, proposal) = (parse_decision(req.decision.as_deref(), req.approve)?, req.reviewed_by.as_deref().unwrap_or("human_director"), s.store.get_context_proposal(&pid).await?);
    let pending = s.store.list_approvals(&proposal.workspace_id, Some(ApprovalStatus::Pending)).await?;
    if let Some(app) = pending.into_iter().find(|a| a.payload.get("proposal_id").and_then(Value::as_str) == Some(pid.as_str())) {
        s.store.resolve_approval(&app.id, approve, reviewer, req.review_comment.as_deref()).await?;
        let _ = s.orchestrator_tx.send(OrchestratorCommand::ApprovalResolved { approval_id: app.id, approved: approve, continue_with_supplement: false, auto_redispatch: false }).await;
        return Ok(Json(s.store.get_context_proposal(&pid).await?));
    }
    Ok(Json(s.store.resolve_context_patch(&pid, approve, reviewer, req.review_comment.as_deref()).await?))
}

pub(super) async fn list_workspace_channels(State(s): State<AppState>, AxumPath(id): AxumPath<String>, Query(q): Query<RunIdQuery>) -> ApiResult<Json<Vec<DiscussionChannel>>> {
    let _ = s.store.get_workspace(&id).await?; Ok(Json(s.store.list_channels(&id, q.run_id.as_deref()).await?))
}
#[derive(Debug, Deserialize)]
pub(super) struct MessagesQuery { since: Option<DateTime<Utc>>, limit: Option<usize> }
pub(super) async fn list_channel_messages(State(s): State<AppState>, AxumPath(cid): AxumPath<String>, Query(q): Query<MessagesQuery>) -> ApiResult<Json<Vec<DiscussionMessage>>> {
    let _ = s.store.get_channel(&cid).await?; Ok(Json(s.store.list_discussion_messages(&cid, q.since, q.limit).await?))
}
#[derive(Debug, Deserialize)]
pub(super) struct PostChannelMessageRequest { content: String, sender_id: Option<String>, sender_name: Option<String>, sender_type: Option<SenderType>, task_id: Option<String>, reply_to_id: Option<String> }
pub(super) async fn post_channel_message(State(s): State<AppState>, AxumPath(cid): AxumPath<String>, Json(req): Json<PostChannelMessageRequest>) -> ApiResult<(StatusCode, Json<DiscussionMessage>)> {
    require_nonempty(&req.content, "message content must not be empty")?;
    let (sender_type, sender_name) = (req.sender_type.unwrap_or(SenderType::HumanDirector), req.sender_name.unwrap_or_else(|| "Human Director".to_string()));
    let msg = if sender_type == SenderType::HumanDirector && req.task_id.is_none() {
        s.store.post_human_interjection(&cid, &sender_name, &req.content, req.reply_to_id.as_deref()).await?
    } else {
        let sender_id = req.sender_id.unwrap_or_else(|| match sender_type {
            SenderType::HumanDirector => format!("human:{sender_name}"), SenderType::System => "system".to_string(), SenderType::Agent => "agent:unknown".to_string(),
        });
        s.store.post_discussion_message(&cid, &sender_id, &sender_name, sender_type, req.task_id.as_deref(), &req.content, req.reply_to_id.as_deref()).await?.0
    };
    Ok((StatusCode::CREATED, Json(msg)))
}

#[derive(Debug, Deserialize)]
pub(super) struct ApprovalFilterQuery { workspace_id: Option<String>, status: Option<ApprovalStatus> }
pub(super) async fn list_workspace_approvals(State(s): State<AppState>, AxumPath(id): AxumPath<String>, Query(q): Query<ApprovalFilterQuery>) -> ApiResult<Json<Vec<ApprovalRequest>>> {
    let _ = s.store.get_workspace(&id).await?; Ok(Json(s.store.list_approvals(&id, q.status).await?))
}
pub(super) async fn list_all_approvals(State(s): State<AppState>, Query(q): Query<ApprovalFilterQuery>) -> ApiResult<Json<Vec<ApprovalRequest>>> {
    let sort_all = q.workspace_id.is_none();
    let mut out = collect_across_workspaces(&s, q.workspace_id, |ws| { let (st, status) = (s.store.clone(), q.status); async move { st.list_approvals(&ws, status).await } }).await?;
    if sort_all { out.sort_by_key(|a| std::cmp::Reverse(a.created_at)); }
    Ok(Json(out))
}

#[derive(Debug, Deserialize)]
pub(super) struct ResolveApprovalRequest {
    decision: Option<String>, approve: Option<bool>, decided_by: Option<String>,
    decision_note: Option<String>, human_note: Option<String>, supplement: Option<String>, auto_redispatch: Option<bool>,
}
enum ApprovalResolutionKind { Approved, Rejected, ContinueWithSupplement }
fn parse_approval_resolution(decision: Option<&str>, approve: Option<bool>) -> ApiResult<ApprovalResolutionKind> {
    if let Some(d) = trim_opt_str(decision).map(str::to_ascii_lowercase) {
        return match d.as_str() {
            "approved" | "approve" | "accept" => Ok(ApprovalResolutionKind::Approved),
            "rejected" | "reject" | "decline" => Ok(ApprovalResolutionKind::Rejected),
            "continue" | "supplement" | "revise" | "request_changes" | "continue_with_supplement" => Ok(ApprovalResolutionKind::ContinueWithSupplement),
            other => Err(LokiroError::Validation(format!("invalid decision '{other}', expected approved, rejected, or continue")).into()),
        };
    }
    match approve {
        Some(true) => Ok(ApprovalResolutionKind::Approved), Some(false) => Ok(ApprovalResolutionKind::Rejected),
        None => Err(LokiroError::Validation("missing decision or approve field".into()).into()),
    }
}
pub(super) async fn resolve_approval(State(s): State<AppState>, AxumPath(approval_id): AxumPath<String>, Json(req): Json<ResolveApprovalRequest>) -> ApiResult<Json<ApprovalRequest>> {
    let (resolution, decided_by) = (parse_approval_resolution(req.decision.as_deref(), req.approve)?, req.decided_by.as_deref().unwrap_or("human_director"));
    let note = req.supplement.as_deref().or(req.decision_note.as_deref()).or(req.human_note.as_deref());
    let (updated, approve, continue_with_supplement, auto_redispatch) = match resolution {
        ApprovalResolutionKind::ContinueWithSupplement => {
            let supp = trim_opt_str(note).ok_or_else(|| LokiroError::Validation("supplement text is required when continuing an approval".into()))?;
            (s.store.continue_approval_with_supplement(&approval_id, decided_by, supp).await?, false, true, req.auto_redispatch.unwrap_or(true))
        }
        ApprovalResolutionKind::Approved | ApprovalResolutionKind::Rejected => {
            let approve = matches!(resolution, ApprovalResolutionKind::Approved);
            let pending_key = if approve { s.store.get_approval(&approval_id).await.ok().filter(|a| a.kind == lokiro_core::ApprovalKind::TaskCompletion).and_then(|a| a.run_id.zip(a.task_id)) } else { None };
            if let Some((ref rid, ref tid)) = pending_key { crate::orchestrator::mark_approval_merge_pending(rid, tid).await; }
            let updated = match s.store.resolve_approval_with_options(&approval_id, approve, decided_by, note, false).await {
                Ok(u) => u,
                Err(err) => { if let Some((ref rid, ref tid)) = pending_key { crate::orchestrator::clear_approval_merge_pending(rid, tid).await; } return Err(err.into()); }
            };
            (updated, approve, false, false)
        }
    };
    s.reconcile_workspace_leases(&updated.workspace_id).await;
    s.relay_runtime_approval(&approval_id, approve).await;
    let _ = s.orchestrator_tx.send(OrchestratorCommand::ApprovalResolved { approval_id, approved: approve, continue_with_supplement, auto_redispatch }).await;
    Ok(Json(updated))
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct SummarizeApprovalRequest { #[serde(flatten)] model_override: ModelOverrideFields, #[serde(default)] language: Option<String>, #[serde(default)] use_mock: bool }
#[derive(Debug, Serialize)]
pub(super) struct SummarizeApprovalResponse { approval: ApprovalRequest, summary: orchestrator::ApprovalAiSummary }
pub(super) async fn summarize_approval(State(s): State<AppState>, AxumPath(aid): AxumPath<String>, Json(req): Json<SummarizeApprovalRequest>) -> ApiResult<Json<SummarizeApprovalResponse>> {
    let ov = req.model_override.into_override();
    let (approval, summary) = orchestrator::summarize_approval_with_model(&s, &aid, ov.as_ref(), req.language.as_deref(), req.use_mock).await?;
    Ok(Json(SummarizeApprovalResponse { approval, summary }))
}
pub(super) async fn submit_approval_summary(State(s): State<AppState>, AxumPath(aid): AxumPath<String>, Json(req): Json<orchestrator::SubmitApprovalSummaryInput>) -> ApiResult<Json<SummarizeApprovalResponse>> {
    let (approval, summary) = orchestrator::submit_approval_summary(&s, &aid, req).await?;
    Ok(Json(SummarizeApprovalResponse { approval, summary }))
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct SummarizePendingApprovalsRequest { #[serde(flatten)] model_override: ModelOverrideFields, #[serde(default)] language: Option<String>, #[serde(default)] force: bool, #[serde(default)] use_mock: bool }
#[derive(Debug, Serialize)]
pub(super) struct SummarizePendingApprovalsResponse { workspace_id: String, summarized: Vec<ApprovalRequest>, skipped_count: usize, failed_count: usize }
pub(super) async fn summarize_pending_approvals(State(s): State<AppState>, AxumPath(id): AxumPath<String>, Json(req): Json<SummarizePendingApprovalsRequest>) -> ApiResult<Json<SummarizePendingApprovalsResponse>> {
    let _ = s.store.get_workspace(&id).await?;
    let (pending, ov) = (s.store.list_approvals(&id, Some(ApprovalStatus::Pending)).await?, req.model_override.into_override());
    let (mut to_summarize, mut skipped_count) = (Vec::new(), 0usize);
    for app in pending {
        let has_summary = app.payload.get("ai_summary").and_then(|v| v.get("conclusion")).and_then(Value::as_str).is_some_and(|t| !t.trim().is_empty());
        if !req.force && has_summary { skipped_count += 1; } else { to_summarize.push(app.id); }
    }
    let (sem, mut join_set) = (std::sync::Arc::new(tokio::sync::Semaphore::new(3)), tokio::task::JoinSet::new());
    for app_id in to_summarize {
        let (st, ov_c, lang, use_mock) = (s.clone(), ov.clone(), req.language.clone(), req.use_mock);
        let permit = sem.clone().acquire_owned().await.map_err(|_| LokiroError::Runtime("approval summarizer semaphore closed".to_string()))?;
        join_set.spawn(async move { let _p = permit; orchestrator::summarize_approval_with_model(&st, &app_id, ov_c.as_ref(), lang.as_deref(), use_mock).await });
    }
    let (mut summarized, mut failed_count) = (Vec::new(), 0usize);
    while let Some(res) = join_set.join_next().await {
        match res {
            Ok(Ok((updated, _))) => summarized.push(updated),
            Ok(Err(err)) => { failed_count += 1; tracing::warn!(error = %err, "summarize_pending_approvals item failed"); }
            Err(err) => { failed_count += 1; tracing::warn!(error = %err, "summarize_pending_approvals join failed"); }
        }
    }
    Ok(Json(SummarizePendingApprovalsResponse { workspace_id: id, summarized, skipped_count, failed_count }))
}
