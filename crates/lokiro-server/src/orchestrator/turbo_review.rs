//! Turbo mode automated AI approval review and overall Git worktree merge driver.
//!
//! When a workflow run executes in `turbo` mode:
//! - Pending `TaskCompletion`, `ContextPatch`, and `CommandExecution` approvals are automatically
//!   summarized and reviewed via [`summarize_approval_with_model`].
//! - Approved `TaskCompletion` items acquire the merge race guard (`mark_approval_merge_pending`)
//!   before resolving the approval, then drive `handle_approval_resolved` ->
//!   `finalize_worktree_merge_or_resolve_conflict` -> DAG advancement -> parent roll-up.
//! - `continue` recommendations trigger at most [`MAX_TURBO_REVISIONS_PER_TASK`] supplemental
//!   revision pass(es) in the existing worktree; explicit `reject` or persistent fatal blockers
//!   escalate safely to human review without infinite loops.

use super::*;

/// Maximum number of automated Turbo supplement revision rounds per task before settling or escalating.
pub const MAX_TURBO_REVISIONS_PER_TASK: usize = 1;

/// Action decided by the Turbo automated approval evaluator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurboReviewDecision {
    /// Approve the pending item and proceed with worktree merge / DAG progression.
    Approve { reason: String },
    /// Return the task to `Ready` with concrete AI reviewer feedback in its existing worktree.
    ContinueWithSupplement { feedback: String },
    /// Leave the approval `Pending` for human review and mark it escalated to avoid retry loops.
    Escalate { reason: String },
}

/// RAII single-flight guard ensuring `in_flight_turbo_reviews` is always released on normal exit,
/// early return, abort, or panic.
struct TurboReviewGuard {
    state: AppState,
    approval_id: String,
    released: bool,
}

impl TurboReviewGuard {
    async fn acquire(state: &AppState, approval_id: &str) -> Option<Self> {
        if state.try_begin_turbo_review(approval_id).await {
            Some(Self {
                state: state.clone(),
                approval_id: approval_id.to_string(),
                released: false,
            })
        } else {
            None
        }
    }

    async fn release(mut self) {
        self.state.finish_turbo_review(&self.approval_id).await;
        self.released = true;
    }
}

impl Drop for TurboReviewGuard {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        if let Ok(mut guard) = self.state.in_flight_turbo_reviews.try_lock() {
            guard.remove(&self.approval_id);
        } else {
            let state = self.state.clone();
            let aid = self.approval_id.clone();
            tokio::spawn(async move {
                state.finish_turbo_review(&aid).await;
            });
        }
    }
}

pub(super) fn is_turbo_reviewable_kind(kind: ApprovalKind) -> bool {
    matches!(
        kind,
        ApprovalKind::TaskCompletion | ApprovalKind::ContextPatch | ApprovalKind::CommandExecution
    )
}

/// Resolves whether `run_id` is currently operating in Turbo mode.
///
/// Authoritatively checks the persisted [`lokiro_core::WorkflowRun::run_mode`] first and backfills
/// `AppState::turbo_runs`. Falls back to the latest `run.mode_changed` / `run.started` audit event
/// and in-memory toggle cache to stay consistent with direct orchestrator command toggles.
pub(super) async fn is_run_turbo_mode(state: &AppState, workspace_id: &str, run_id: &str) -> bool {
    if let Ok(run) = state.store.get_run(run_id).await
        && run.run_mode == lokiro_core::RunMode::Turbo
    {
        state.set_run_turbo_mode(run_id, true).await;
        return true;
    }

    if let Ok(events) = state
        .store
        .list_latest_timeline(workspace_id, Some(run_id), None, None, Some(200))
        .await
    {
        for ev in events.iter().rev() {
            if matches!(ev.event_type.as_str(), "run.mode_changed" | "run.started")
                && let Some(mode) = ev.payload.get("run_mode").and_then(Value::as_str)
            {
                let enabled = mode.eq_ignore_ascii_case("turbo");
                if !enabled && ev.event_type == "run.started" && state.is_run_turbo_enabled(run_id).await {
                    return true;
                }
                state.set_run_turbo_mode(run_id, enabled).await;
                return enabled;
            }
        }
    }

    state.is_run_turbo_enabled(run_id).await
}

fn has_fatal_blocking_risk(summary: &ApprovalAiSummary) -> bool {
    const FATAL_MARKERS: &[&str] = &[
        "panic",
        "fatal",
        "corrupt",
        "data loss",
        "security vulnerability",
        "credential leak",
        "syntax error",
        "compile error",
        "compilation failed",
        "build failed",
        "test failed",
        "tests failed",
        "failure or error keywords",
        "echoes task prompt",
        "echo the task prompt",
        "致命",
        "严重错误",
        "编译失败",
        "构建失败",
        "测试失败",
        "失败/错误关键词",
        "回显提示词",
        "回显任务提示词",
    ];

    let mut haystack = String::new();
    for r in &summary.risks {
        haystack.push_str(r);
        haystack.push('\n');
    }
    haystack.push_str(&summary.recommendation_reason);
    haystack.push('\n');
    haystack.push_str(&summary.verification);
    let lower = haystack.to_ascii_lowercase();

    FATAL_MARKERS.iter().any(|marker| lower.contains(marker))
}

fn build_revision_feedback(summary: &ApprovalAiSummary) -> String {
    let mut parts: Vec<String> = Vec::new();
    let reason = summary.recommendation_reason.trim();
    if !reason.is_empty() {
        parts.push(reason.to_string());
    }
    if !summary.risks.is_empty() {
        parts.push(format!("Risks to address: {}", summary.risks.join("; ")));
    }
    if parts.is_empty() {
        let conc = summary.conclusion.trim();
        if !conc.is_empty() {
            parts.push(format!("Address review finding: {conc}"));
        } else {
            parts.push("Please address the automated Turbo review concerns and verify changes.".to_string());
        }
    }
    format!("[Turbo AI Reviewer] {}", parts.join(" | "))
}

/// Evaluates an [`ApprovalAiSummary`] for a pending [`ApprovalRequest`] in Turbo mode.
pub fn evaluate_turbo_approval_decision(
    summary: &ApprovalAiSummary,
    approval: &ApprovalRequest,
    prior_revisions: usize,
    use_mock: bool,
) -> TurboReviewDecision {
    let _ = use_mock;
    let rec = summary.recommendation.trim().to_ascii_lowercase();
    let default_reason = if !summary.recommendation_reason.trim().is_empty() {
        summary.recommendation_reason.trim().to_string()
    } else if !summary.conclusion.trim().is_empty() {
        summary.conclusion.trim().to_string()
    } else {
        "Automated Turbo review completed.".to_string()
    };

    match rec.as_str() {
        "approve" | "approved" | "accept" => TurboReviewDecision::Approve { reason: default_reason },
        "reject" | "rejected" | "decline" => TurboReviewDecision::Escalate {
            reason: format!("Model recommended reject — escalated for human review: {default_reason}"),
        },
        _ => {
            // "continue" / "supplement" / "revise" / "request_changes"
            if approval.kind == ApprovalKind::CommandExecution {
                return TurboReviewDecision::Escalate {
                    reason: format!(
                        "Command execution approval requires human confirmation: {default_reason}"
                    ),
                };
            }
            if prior_revisions < MAX_TURBO_REVISIONS_PER_TASK {
                TurboReviewDecision::ContinueWithSupplement {
                    feedback: build_revision_feedback(summary),
                }
            } else if has_fatal_blocking_risk(summary) {
                TurboReviewDecision::Escalate {
                    reason: format!(
                        "Turbo revision limit ({MAX_TURBO_REVISIONS_PER_TASK}) reached with blocking risks: {default_reason}"
                    ),
                }
            } else {
                let risk_note = if summary.risks.is_empty() {
                    default_reason
                } else {
                    format!("{default_reason} (accepted after {prior_revisions} revision(s); noted risks: {})", summary.risks.join("; "))
                };
                TurboReviewDecision::Approve { reason: risk_note }
            }
        }
    }
}

async fn count_prior_turbo_revisions(state: &AppState, approval: &ApprovalRequest) -> usize {
    let Some(ref rid) = approval.run_id else {
        return 0;
    };
    let Some(ref tid) = approval.task_id else {
        return 0;
    };
    let Ok(all_approvals) = state.store.list_approvals(&approval.workspace_id, None).await else {
        return 0;
    };
    all_approvals
        .iter()
        .filter(|a| {
            a.id != approval.id
                && a.run_id.as_deref() == Some(rid.as_str())
                && a.task_id.as_deref() == Some(tid.as_str())
                && a.kind == approval.kind
                && a.payload.get("resolution_action").and_then(Value::as_str)
                    == Some("continue_with_supplement")
                && a.decided_by
                    .as_deref()
                    .is_some_and(|d| d.starts_with("turbo_reviewer:"))
        })
        .count()
}

async fn emit_turbo_escalated(
    state: &AppState,
    approval: &ApprovalRequest,
    reason: &str,
    risks: &[String],
) {
    state.mark_turbo_approval_escalated(&approval.id).await;
    let _ = state
        .store
        .append_audit_event(
            &approval.workspace_id,
            approval.run_id.as_deref(),
            approval.task_id.as_deref(),
            approval.agent_id.as_deref(),
            "turbo.review_escalated",
            "system:turbo_reviewer",
            json!({
                "approval_id": approval.id,
                "reason": reason,
                "risks": risks,
            }),
        )
        .await;
}

/// Automatically reviews and settles a single pending approval belonging to an active Turbo run.
pub(super) async fn review_and_settle_approval_turbo(state: &AppState, approval_id: &str) {
    if state.is_turbo_approval_escalated(approval_id).await {
        return;
    }

    let Some(guard) = TurboReviewGuard::acquire(state, approval_id).await else {
        return;
    };

    let Ok(approval) = state.store.get_approval(approval_id).await else {
        guard.release().await;
        return;
    };

    if approval.status != ApprovalStatus::Pending
        || !is_turbo_reviewable_kind(approval.kind)
        || is_dialogue_escalation_approval(&approval)
    {
        guard.release().await;
        return;
    }

    let Some(ref rid) = approval.run_id else {
        guard.release().await;
        return;
    };

    let Ok(run) = state.store.get_run(rid).await else {
        guard.release().await;
        return;
    };

    if !matches!(
        run.status,
        lokiro_core::RunStatus::Running | lokiro_core::RunStatus::WaitingApproval
    ) || !is_run_turbo_mode(state, &approval.workspace_id, rid).await
    {
        guard.release().await;
        return;
    }

    let _ = state
        .store
        .append_audit_event(
            &approval.workspace_id,
            Some(rid),
            approval.task_id.as_deref(),
            approval.agent_id.as_deref(),
            "turbo.review_started",
            "system:turbo_reviewer",
            json!({
                "approval_id": approval.id,
                "kind": approval.kind,
                "task_id": approval.task_id,
            }),
        )
        .await;

    let dispatch_mode = run_dispatch_mode(&state.store, rid).await;
    let use_mock = dispatch_mode == RunDispatchMode::Mock;
    let run_override = run_model_override(&state.store, rid).await;

    let existing_summary = approval
        .payload
        .get("ai_summary")
        .and_then(|v| serde_json::from_value::<ApprovalAiSummary>(v.clone()).ok())
        .filter(|s| !s.conclusion.trim().is_empty());

    let summary = if let Some(existing) = existing_summary {
        existing
    } else {
        match summarize_approval_with_model(
            state,
            approval_id,
            run_override.as_ref(),
            None,
            use_mock,
        )
        .await
        {
            Ok((_updated, s)) => s,
            Err(err) => {
                let reason = format!("Turbo AI summary generation failed: {err}");
                tracing::warn!(%approval_id, run_id = %rid, error = %err, "turbo review summarization failed; escalating");
                emit_turbo_escalated(state, &approval, &reason, std::slice::from_ref(&reason)).await;
                guard.release().await;
                return;
            }
        }
    };

    // Re-check approval & run state after potentially slow model summarization so a human decision
    // or mode switch back to `default` is never overridden.
    let Ok(latest_approval) = state.store.get_approval(approval_id).await else {
        guard.release().await;
        return;
    };
    let Ok(latest_run) = state.store.get_run(rid).await else {
        guard.release().await;
        return;
    };
    if latest_approval.status != ApprovalStatus::Pending
        || !matches!(
            latest_run.status,
            lokiro_core::RunStatus::Running | lokiro_core::RunStatus::WaitingApproval
        )
        || !is_run_turbo_mode(state, &latest_approval.workspace_id, rid).await
    {
        guard.release().await;
        return;
    }

    let prior_revisions = count_prior_turbo_revisions(state, &latest_approval).await;
    let decision =
        evaluate_turbo_approval_decision(&summary, &latest_approval, prior_revisions, use_mock);

    let provider_label = if summary.provider.trim().is_empty() {
        "local"
    } else {
        summary.provider.trim()
    };
    let model_label = if summary.model.trim().is_empty() {
        "default"
    } else {
        summary.model.trim()
    };
    let decided_by = format!("turbo_reviewer:{provider_label}/{model_label}");

    match decision {
        TurboReviewDecision::Approve { reason } => {
            let note = if reason.trim().is_empty() || reason.trim() == summary.conclusion.trim() {
                format!("[Turbo AI Review] {}", summary.conclusion.trim())
            } else {
                format!("[Turbo AI Review] {} — {}", summary.conclusion.trim(), reason.trim())
            };

            // Strictly acquire the merge race guard BEFORE resolving a TaskCompletion approval
            // (mirrors `routes/collab_context.rs:329-346`) so concurrent DAG advancement waits
            // for `finalize_worktree_merge_or_resolve_conflict` to complete.
            let pending_merge_key = if latest_approval.kind == ApprovalKind::TaskCompletion {
                latest_approval.run_id.clone().zip(latest_approval.task_id.clone())
            } else {
                None
            };
            if let Some((ref m_rid, ref m_tid)) = pending_merge_key {
                mark_approval_merge_pending(m_rid, m_tid).await;
            }

            let updated = match state
                .store
                .resolve_approval_with_options(approval_id, true, &decided_by, Some(&note), false)
                .await
            {
                Ok(u) => u,
                Err(err) => {
                    if let Some((ref m_rid, ref m_tid)) = pending_merge_key {
                        clear_approval_merge_pending(m_rid, m_tid).await;
                    }
                    tracing::debug!(%approval_id, run_id = %rid, error = %err, "turbo approve skipped after concurrent resolution");
                    guard.release().await;
                    return;
                }
            };

            state.reconcile_workspace_leases(&updated.workspace_id).await;
            state.relay_runtime_approval(approval_id, true).await;

            let _ = state
                .store
                .append_audit_event(
                    &updated.workspace_id,
                    Some(rid),
                    updated.task_id.as_deref(),
                    updated.agent_id.as_deref(),
                    "turbo.review_decided",
                    &decided_by,
                    json!({
                        "approval_id": updated.id,
                        "decision": "approve",
                        "reviewer": &decided_by,
                        "model": model_label,
                        "conclusion": &summary.conclusion,
                        "reason": &reason,
                    }),
                )
                .await;

            handle_approval_resolved(state, approval_id, true, false, false).await;
        }
        TurboReviewDecision::ContinueWithSupplement { feedback } => {
            match state
                .store
                .continue_approval_with_supplement(approval_id, &decided_by, &feedback)
                .await
            {
                Ok(updated) => {
                    state.reconcile_workspace_leases(&updated.workspace_id).await;
                    state.relay_runtime_approval(approval_id, false).await;
                    let _ = state
                        .store
                        .append_audit_event(
                            &updated.workspace_id,
                            Some(rid),
                            updated.task_id.as_deref(),
                            updated.agent_id.as_deref(),
                            "turbo.review_decided",
                            &decided_by,
                            json!({
                                "approval_id": updated.id,
                                "decision": "continue",
                                "reviewer": &decided_by,
                                "model": model_label,
                                "conclusion": &summary.conclusion,
                                "reason": &feedback,
                            }),
                        )
                        .await;
                    handle_approval_resolved(state, approval_id, false, true, true).await;
                }
                Err(err) => {
                    tracing::debug!(%approval_id, run_id = %rid, error = %err, "turbo continue_with_supplement skipped");
                }
            }
        }
        TurboReviewDecision::Escalate { reason } => {
            emit_turbo_escalated(state, &latest_approval, &reason, &summary.risks).await;
        }
    }

    guard.release().await;
}

/// Scans and sequentially reviews/merges all eligible pending approvals for a Turbo-enabled `run_id`
/// in chronological (`created_at ASC`) order.
pub(super) async fn sweep_turbo_pending_approvals_for_run(state: &AppState, run_id: &str) {
    let Ok(run) = state.store.get_run(run_id).await else {
        return;
    };
    if !matches!(
        run.status,
        lokiro_core::RunStatus::Running | lokiro_core::RunStatus::WaitingApproval
    ) {
        return;
    }
    if !is_run_turbo_mode(state, &run.workspace_id, run_id).await {
        return;
    }

    let Ok(pending) = state
        .store
        .list_approvals(&run.workspace_id, Some(ApprovalStatus::Pending))
        .await
    else {
        return;
    };

    let mut eligible: Vec<ApprovalRequest> = pending
        .into_iter()
        .filter(|a| {
            a.run_id.as_deref() == Some(run_id)
                && is_turbo_reviewable_kind(a.kind)
                && !is_dialogue_escalation_approval(a)
        })
        .collect();
    eligible.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));

    for app in eligible {
        if state.is_turbo_approval_escalated(&app.id).await {
            continue;
        }
        if !is_run_turbo_mode(state, &run.workspace_id, run_id).await {
            break;
        }
        review_and_settle_approval_turbo(state, &app.id).await;
    }
}
