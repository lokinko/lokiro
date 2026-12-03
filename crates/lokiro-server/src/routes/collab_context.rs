use super::*;

// =============================================================================
// Master Context
// =============================================================================

#[derive(Debug, Serialize)]
pub(super) struct WorkspaceContextResponse { docs: Vec<MasterContextDoc>, proposals: Vec<ContextPatchProposal> }

pub(super) async fn get_workspace_context(State(state): State<AppState>, AxumPath(id): AxumPath<String>) -> ApiResult<Json<WorkspaceContextResponse>> {
    let _ = state.store.get_workspace(&id).await?;
    let docs = state.store.list_context_docs(&id).await?;
    let proposals = state.store.list_context_proposals(&id, None).await?;
    Ok(Json(WorkspaceContextResponse { docs, proposals }))
}

#[derive(Debug, Deserialize)]
pub(super) struct TaskContextPacketQuery {
    run_id: Option<String>,
    token_budget: Option<usize>,
}

#[derive(Debug, Serialize)]
pub(super) struct TaskContextPacketPreviewResponse {
    packet: lokiro_core::ContextPacket,
    stable_prefix: String,
    volatile_delta: String,
    stable_prefix_tokens: usize,
    volatile_delta_tokens: usize,
    default_token_budget: usize,
}

pub(super) async fn get_task_context_packet(
    State(state): State<AppState>,
    AxumPath(task_id): AxumPath<String>,
    Query(q): Query<TaskContextPacketQuery>,
) -> ApiResult<Json<TaskContextPacketPreviewResponse>> {
    let task = state.store.get_task(&task_id).await?;
    let packet = lokiro_mcp::resources::assemble_context_packet(
        &state.store,
        &task.workspace_id,
        &task_id,
        q.run_id.as_deref(),
        q.token_budget,
    )
    .await?;
    let (stable_prefix, volatile_delta) = lokiro_core::render_layered_context_sections(&packet);
    let stable_prefix_tokens = lokiro_core::estimate_tokens(&stable_prefix);
    let volatile_delta_tokens = lokiro_core::estimate_tokens(&volatile_delta);

    Ok(Json(TaskContextPacketPreviewResponse {
        packet,
        stable_prefix,
        volatile_delta,
        stable_prefix_tokens,
        volatile_delta_tokens,
        default_token_budget: lokiro_core::DEFAULT_CONTEXT_TOKEN_BUDGET,
    }))
}

#[derive(Debug, Serialize)]
pub(super) struct WorkspaceArchMapResponse {
    workspace_id: String,
    arch_map: String,
    arch_map_tokens: usize,
    has_pinned_architecture_doc: bool,
    pinned_docs_tokens: usize,
    total_docs_tokens: usize,
    default_token_budget: usize,
}

pub(super) async fn get_workspace_arch_map(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<WorkspaceArchMapResponse>> {
    let ws = state.store.get_workspace(&id).await?;
    let resolved_root = resolve_local_workspace_root_path(&ws.root_path);
    let root_path_buf = PathBuf::from(if resolved_root.is_empty() { ws.root_path.clone() } else { resolved_root });

    let arch_map = tokio::task::spawn_blocking(move || orchestrator::build_or_get_workspace_arch_map(&root_path_buf))
        .await
        .map_err(|err| LokiroError::Internal(format!("workspace arch-map task failed: {err}")))?;

    let docs = state.store.list_context_docs(&id).await?;
    let has_pinned_architecture_doc = docs.iter().filter(|d| d.pinned).any(|d| {
        let slug = d.slug.to_ascii_lowercase();
        let title = d.title.to_ascii_lowercase();
        slug.contains("arch")
            || slug.contains("map")
            || slug.contains("index")
            || slug.contains("overview")
            || title.contains("architecture")
            || title.contains("hot-file")
            || title.contains("codebase map")
    });

    let arch_map_tokens = lokiro_core::estimate_tokens(&arch_map);
    let pinned_docs_tokens: usize = docs
        .iter()
        .filter(|d| d.pinned)
        .map(|d| lokiro_core::estimate_tokens(&d.title) + lokiro_core::estimate_tokens(&d.content))
        .sum();
    let total_docs_tokens: usize = docs
        .iter()
        .map(|d| lokiro_core::estimate_tokens(&d.title) + lokiro_core::estimate_tokens(&d.content))
        .sum();

    Ok(Json(WorkspaceArchMapResponse {
        workspace_id: id,
        arch_map,
        arch_map_tokens,
        has_pinned_architecture_doc,
        pinned_docs_tokens,
        total_docs_tokens,
        default_token_budget: lokiro_core::DEFAULT_CONTEXT_TOKEN_BUDGET,
    }))
}

#[derive(Debug, Deserialize)]
pub(super) struct CreateContextDocRequest {
    slug: String, title: String, content: String,
    #[serde(default)] pinned: bool,
    #[serde(default)] tags: Vec<String>,
    updated_by: Option<String>, summary: Option<String>,
}

pub(super) async fn create_context_doc(
    State(state): State<AppState>, AxumPath(id): AxumPath<String>, Json(req): Json<CreateContextDocRequest>,
) -> ApiResult<(StatusCode, Json<MasterContextDoc>)> {
    let _ = state.store.get_workspace(&id).await?;
    if req.slug.trim().is_empty() { return Err(LokiroError::Validation("context doc slug must not be empty".into()).into()); }
    let now = Utc::now();
    let doc = MasterContextDoc {
        id: Uuid::new_v4().to_string(), workspace_id: id, slug: req.slug.trim().to_string(), title: req.title, content: req.content, version: 1, pinned: req.pinned,
        tags: req.tags, updated_by: req.updated_by.unwrap_or_else(|| "human_director".to_string()), created_at: now, updated_at: now,
    };
    let summary = req.summary.as_deref().unwrap_or("initial revision");
    let created = state.store.create_context_doc(doc, summary).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

pub(super) async fn get_context_doc(
    State(state): State<AppState>, AxumPath(doc_id): AxumPath<String>,
) -> ApiResult<Json<MasterContextDoc>> { Ok(Json(state.store.get_context_doc(&doc_id).await?)) }

#[derive(Debug, Deserialize)]
pub(super) struct UpdateContextDocRequest {
    title: Option<String>, content: Option<String>, pinned: Option<bool>, tags: Option<Vec<String>>, expected_version: Option<i64>, base_version: Option<i64>, summary: Option<String>, updated_by: Option<String>,
}

pub(super) async fn update_context_doc(State(state): State<AppState>, AxumPath(doc_id): AxumPath<String>, Json(req): Json<UpdateContextDocRequest>) -> ApiResult<Json<MasterContextDoc>> {
    let existing = state.store.get_context_doc(&doc_id).await?;
    let base_version = req.base_version.or(req.expected_version);

    if let Some(expected) = base_version
        && existing.version != expected
    {
        return Err(LokiroError::Conflict(format!("context doc '{doc_id}' version mismatch: expected {expected}, current {}", existing.version)).into());
    }

    if req.title.is_some() || req.pinned.is_some() || req.tags.is_some() {
        state.store.update_context_doc_metadata(&doc_id, req.title.as_deref(), req.pinned, req.tags).await?;
    }

    if let Some(content) = req.content {
        let ver = base_version.unwrap_or(existing.version);
        let author = req.updated_by.as_deref().unwrap_or("human_director");
        let summary = req.summary.as_deref().unwrap_or("updated via API");
        let (updated, _) = state.store.apply_context_revision(&doc_id, ver, &content, summary, author, None).await?;
        return Ok(Json(updated));
    }

    Ok(Json(state.store.get_context_doc(&doc_id).await?))
}

pub(super) async fn list_context_revisions(State(state): State<AppState>, AxumPath(doc_id): AxumPath<String>) -> ApiResult<Json<Vec<MasterContextRevision>>> {
    let _ = state.store.get_context_doc(&doc_id).await?;
    Ok(Json(state.store.list_context_revisions(&doc_id).await?))
}

#[derive(Debug, Deserialize)]
pub(super) struct ProposalFilterQuery { status: Option<PatchStatus> }

pub(super) async fn list_context_proposals(State(state): State<AppState>, AxumPath(id): AxumPath<String>, Query(q): Query<ProposalFilterQuery>) -> ApiResult<Json<Vec<ContextPatchProposal>>> {
    let _ = state.store.get_workspace(&id).await?;
    Ok(Json(state.store.list_context_proposals(&id, q.status).await?))
}

#[derive(Debug, Deserialize)]
pub(super) struct ProposeContextPatchRequest {
    doc_id: String, base_version: i64, proposed_content: String, diff_summary: String, rationale: String, proposer_agent_id: Option<String>, task_id: Option<String>,
}

pub(super) async fn propose_context_patch(State(state): State<AppState>, AxumPath(id): AxumPath<String>, Json(req): Json<ProposeContextPatchRequest>) -> ApiResult<(StatusCode, Json<Value>)> {
    let _ = state.store.get_workspace(&id).await?;
    let (proposal, approval) = state.store.propose_context_patch(&id, &req.doc_id, req.base_version, &req.proposed_content, &req.diff_summary, &req.rationale, req.proposer_agent_id.as_deref(), req.task_id.as_deref()).await?;
    Ok((StatusCode::CREATED, Json(json!({ "proposal": proposal, "approval": approval }))))
}

#[derive(Debug, Deserialize)]
pub(super) struct ResolvePatchProposalRequest { decision: Option<String>, approve: Option<bool>, reviewed_by: Option<String>, review_comment: Option<String> }

pub(super) async fn resolve_context_proposal(
    State(state): State<AppState>, AxumPath(proposal_id): AxumPath<String>, Json(req): Json<ResolvePatchProposalRequest>,
) -> ApiResult<Json<ContextPatchProposal>> {
    let approve = parse_decision(req.decision.as_deref(), req.approve)?;
    let reviewer = req.reviewed_by.as_deref().unwrap_or("human_director");
    let proposal = state.store.get_context_proposal(&proposal_id).await?;

    // If a linked pending ApprovalRequest exists, resolve via store.resolve_approval
    // so both tables (`approvals` and `context_patch_proposals`) stay consistent.
    let pending = state.store.list_approvals(&proposal.workspace_id, Some(ApprovalStatus::Pending)).await?;
    if let Some(app) = pending.into_iter().find(|a| {
        a.payload.get("proposal_id").and_then(Value::as_str).is_some_and(|pid| pid == proposal_id)
    }) {
        state.store.resolve_approval(&app.id, approve, reviewer, req.review_comment.as_deref()).await?;
        let _ = state.orchestrator_tx.send(OrchestratorCommand::ApprovalResolved { approval_id: app.id, approved: approve, continue_with_supplement: false, auto_redispatch: false }).await;
        return Ok(Json(state.store.get_context_proposal(&proposal_id).await?));
    }

    let updated = state.store.resolve_context_patch(&proposal_id, approve, reviewer, req.review_comment.as_deref()).await?;
    Ok(Json(updated))
}

// =============================================================================
// Bounded Discussions
// =============================================================================

#[derive(Debug, Deserialize)]
pub(super) struct ChannelListQuery { run_id: Option<String> }

pub(super) async fn list_workspace_channels(State(state): State<AppState>, AxumPath(id): AxumPath<String>, Query(q): Query<ChannelListQuery>) -> ApiResult<Json<Vec<DiscussionChannel>>> {
    let _ = state.store.get_workspace(&id).await?;
    Ok(Json(state.store.list_channels(&id, q.run_id.as_deref()).await?))
}

#[derive(Debug, Deserialize)]
pub(super) struct MessagesQuery { since: Option<DateTime<Utc>>, limit: Option<usize> }

pub(super) async fn list_channel_messages(State(state): State<AppState>, AxumPath(channel_id): AxumPath<String>, Query(q): Query<MessagesQuery>) -> ApiResult<Json<Vec<DiscussionMessage>>> {
    let _ = state.store.get_channel(&channel_id).await?;
    Ok(Json(state .store.list_discussion_messages(&channel_id, q.since, q.limit) .await?))
}

#[derive(Debug, Deserialize)]
pub(super) struct PostChannelMessageRequest {
    content: String, sender_id: Option<String>, sender_name: Option<String>, sender_type: Option<SenderType>, task_id: Option<String>, reply_to_id: Option<String>,
}

pub(super) async fn post_channel_message(
    State(state): State<AppState>, AxumPath(channel_id): AxumPath<String>, Json(req): Json<PostChannelMessageRequest>,
) -> ApiResult<(StatusCode, Json<DiscussionMessage>)> {
    if req.content.trim().is_empty() { return Err(LokiroError::Validation("message content must not be empty".into()).into()); }
    let sender_type = req.sender_type.unwrap_or(SenderType::HumanDirector);
    let sender_name = req.sender_name.unwrap_or_else(|| "Human Director".to_string());

    let msg = if sender_type == SenderType::HumanDirector && req.task_id.is_none() {
        state.store.post_human_interjection(&channel_id, &sender_name, &req.content, req.reply_to_id.as_deref()).await?
    } else {
        let sender_id = req.sender_id.unwrap_or_else(|| match sender_type { SenderType::HumanDirector => format!("human:{sender_name}"), SenderType::System => "system".to_string(), SenderType::Agent => "agent:unknown".to_string() });
        let (msg, _) = state.store.post_discussion_message(&channel_id, &sender_id, &sender_name, sender_type, req.task_id.as_deref(), &req.content, req.reply_to_id.as_deref()).await?;
        msg
    };

    Ok((StatusCode::CREATED, Json(msg)))
}

// =============================================================================
// Approvals
// =============================================================================

#[derive(Debug, Deserialize)]
pub(super) struct ApprovalFilterQuery { workspace_id: Option<String>, status: Option<ApprovalStatus> }

pub(super) async fn list_workspace_approvals(State(state): State<AppState>, AxumPath(id): AxumPath<String>, Query(q): Query<ApprovalFilterQuery>) -> ApiResult<Json<Vec<ApprovalRequest>>> {
    let _ = state.store.get_workspace(&id).await?;
    Ok(Json(state.store.list_approvals(&id, q.status).await?))
}

pub(super) async fn list_all_approvals(State(state): State<AppState>, Query(q): Query<ApprovalFilterQuery>) -> ApiResult<Json<Vec<ApprovalRequest>>> {
    if let Some(ws_id) = q.workspace_id { return Ok(Json(state.store.list_approvals(&ws_id, q.status).await?)); }
    let workspaces = state.store.list_workspaces().await?;
    let mut out = Vec::new();
    for ws in workspaces { out.extend(state.store.list_approvals(&ws.id, q.status).await?); }
    out.sort_by_key(|a| std::cmp::Reverse(a.created_at));
    Ok(Json(out))
}

#[derive(Debug, Deserialize)]
pub(super) struct ResolveApprovalRequest {
    decision: Option<String>, approve: Option<bool>, decided_by: Option<String>, decision_note: Option<String>, human_note: Option<String>, supplement: Option<String>, auto_redispatch: Option<bool>,
}

pub(super) enum ApprovalResolutionKind { Approved, Rejected, ContinueWithSupplement }

pub(super) fn parse_approval_resolution(decision: Option<&str>, approve: Option<bool>) -> ApiResult<ApprovalResolutionKind> {
    if let Some(d) = decision.map(str::trim).filter(|s| !s.is_empty()).map(str::to_ascii_lowercase)
    {
        return match d.as_str() {
            "approved" | "approve" | "accept" => Ok(ApprovalResolutionKind::Approved), "rejected" | "reject" | "decline" => Ok(ApprovalResolutionKind::Rejected),
            "continue"
            | "supplement"
            | "revise"
            | "request_changes"
            | "continue_with_supplement" => Ok(ApprovalResolutionKind::ContinueWithSupplement), other => Err(LokiroError::Validation(format!("invalid decision '{other}', expected approved, rejected, or continue")).into()),
        };
    }
    match approve { Some(true) => Ok(ApprovalResolutionKind::Approved), Some(false) => Ok(ApprovalResolutionKind::Rejected), None => Err(LokiroError::Validation("missing decision or approve field".into()).into()) }
}

pub(super) async fn resolve_approval(State(state): State<AppState>, AxumPath(approval_id): AxumPath<String>, Json(req): Json<ResolveApprovalRequest>) -> ApiResult<Json<ApprovalRequest>> {
    let resolution = parse_approval_resolution(req.decision.as_deref(), req.approve)?;
    let decided_by = req.decided_by.as_deref().unwrap_or("human_director");
    let note = req.supplement.as_deref().or(req.decision_note.as_deref()).or(req.human_note.as_deref());

    match resolution {
        ApprovalResolutionKind::ContinueWithSupplement => {
            let supplement = note.map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| { LokiroError::Validation("supplement text is required when continuing an approval".into()) })?;
            let updated = state.store.continue_approval_with_supplement(&approval_id, decided_by, supplement).await?;
            state.reconcile_workspace_leases(&updated.workspace_id).await;
            state.relay_runtime_approval(&approval_id, false).await;
            let _ = state.orchestrator_tx.send(OrchestratorCommand::ApprovalResolved { approval_id, approved: false, continue_with_supplement: true, auto_redispatch: req.auto_redispatch.unwrap_or(true) }).await;
            Ok(Json(updated))
        }
        ApprovalResolutionKind::Approved | ApprovalResolutionKind::Rejected => {
            let approve = matches!(resolution, ApprovalResolutionKind::Approved);
            // Guard against concurrent DAG advancement between marking a TaskCompletion task
            // `Done` and finishing its deferred Git worktree merge / conflict resolution.
            let pending_merge_key = if approve {
                state.store.get_approval(&approval_id).await.ok().and_then(|a| { if a.kind == lokiro_core::ApprovalKind::TaskCompletion { a.run_id.zip(a.task_id) } else { None } })
            } else { None };
            if let Some((ref rid, ref tid)) = pending_merge_key { crate::orchestrator::mark_approval_merge_pending(rid, tid).await; }
            let updated = match state.store.resolve_approval_with_options(&approval_id, approve, decided_by, note, false).await
            {
                Ok(u) => u,
                Err(err) => {
                    if let Some((ref rid, ref tid)) = pending_merge_key { crate::orchestrator::clear_approval_merge_pending(rid, tid).await; }
                    return Err(err.into());
                }
            };
            state.reconcile_workspace_leases(&updated.workspace_id).await;

            // Immediately wake any waiting runtime adapter oneshot channel and notify orchestrator
            // so any deferred Git worktree merge finishes BEFORE unlocking downstream tasks.
            state.relay_runtime_approval(&approval_id, approve).await;
            let _ = state.orchestrator_tx.send(OrchestratorCommand::ApprovalResolved { approval_id, approved: approve, continue_with_supplement: false, auto_redispatch: false }).await;

            Ok(Json(updated))
        }
    }
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct SummarizeApprovalRequest {
    #[serde(default)] provider: Option<AgentProvider>,
    #[serde(default)] model: Option<String>,
    #[serde(default)] effort: Option<ReasoningEffort>,
    #[serde(default)] language: Option<String>,
    #[serde(default)] use_mock: bool,
}

#[derive(Debug, Serialize)]
pub(super) struct SummarizeApprovalResponse { approval: ApprovalRequest, summary: orchestrator::ApprovalAiSummary }

pub(super) async fn summarize_approval(
    State(state): State<AppState>, AxumPath(approval_id): AxumPath<String>, Json(req): Json<SummarizeApprovalRequest>,
) -> ApiResult<Json<SummarizeApprovalResponse>> {
    let clean_model = req.model.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let override_cfg =
        if req.provider.is_some() || clean_model.is_some() || req.effort.is_some() {
            Some(OrchestratorModelOverride { provider: req.provider, model: clean_model, effort: req.effort })
        } else { None };
    let (approval, summary) = orchestrator::summarize_approval_with_model(&state, &approval_id, override_cfg.as_ref(), req.language.as_deref(), req.use_mock).await?;
    Ok(Json(SummarizeApprovalResponse { approval, summary }))
}

pub(super) async fn submit_approval_summary(
    State(state): State<AppState>, AxumPath(approval_id): AxumPath<String>, Json(req): Json<orchestrator::SubmitApprovalSummaryInput>,
) -> ApiResult<Json<SummarizeApprovalResponse>> {
    let (approval, summary) =
        orchestrator::submit_approval_summary(&state, &approval_id, req).await?;
    Ok(Json(SummarizeApprovalResponse { approval, summary }))
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct SummarizePendingApprovalsRequest {
    #[serde(default)] provider: Option<AgentProvider>,
    #[serde(default)] model: Option<String>,
    #[serde(default)] effort: Option<ReasoningEffort>,
    #[serde(default)] language: Option<String>,
    #[serde(default)] force: bool,
    #[serde(default)] use_mock: bool,
}

#[derive(Debug, Serialize)]
pub(super) struct SummarizePendingApprovalsResponse { workspace_id: String, summarized: Vec<ApprovalRequest>, skipped_count: usize, failed_count: usize }

pub(super) async fn summarize_pending_approvals(
    State(state): State<AppState>, AxumPath(id): AxumPath<String>, Json(req): Json<SummarizePendingApprovalsRequest>,
) -> ApiResult<Json<SummarizePendingApprovalsResponse>> {
    let _ = state.store.get_workspace(&id).await?;
    let pending = state.store.list_approvals(&id, Some(ApprovalStatus::Pending)).await?;

    let clean_model = req.model.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let override_cfg =
        if req.provider.is_some() || clean_model.is_some() || req.effort.is_some() {
            Some(OrchestratorModelOverride { provider: req.provider, model: clean_model, effort: req.effort })
        } else { None };

    let mut to_summarize = Vec::new();
    let mut skipped_count = 0usize;
    for app in pending {
        let has_summary = app.payload.get("ai_summary").and_then(|v| v.get("conclusion")).and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty());
        if !req.force && has_summary { skipped_count += 1; } else { to_summarize.push(app.id); }
    }

    let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(3));
    let mut join_set = tokio::task::JoinSet::new();
    for app_id in to_summarize {
        let st = state.clone();
        let ov = override_cfg.clone();
        let lang = req.language.clone();
        let use_mock = req.use_mock;
        let permit = sem.clone().acquire_owned().await.map_err(|_| { LokiroError::Runtime("approval summarizer semaphore closed".to_string()) })?;
        join_set.spawn(async move {
            let _permit = permit;
            orchestrator::summarize_approval_with_model(&st, &app_id, ov.as_ref(), lang.as_deref(), use_mock).await
        });
    }

    let mut summarized = Vec::new();
    let mut failed_count = 0usize;
    while let Some(res) = join_set.join_next().await {
        match res {
            Ok(Ok((updated, _summary))) => summarized.push(updated),
            Ok(Err(err)) => { failed_count += 1; tracing::warn!(error = %err, "summarize_pending_approvals item failed"); }
            Err(err) => { failed_count += 1; tracing::warn!(error = %err, "summarize_pending_approvals join failed"); }
        }
    }

    Ok(Json(SummarizePendingApprovalsResponse { workspace_id: id, summarized, skipped_count, failed_count }))
}
