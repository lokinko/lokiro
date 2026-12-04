//! End-to-end integration tests for Turbo mode automated approval review and Git worktree merging.
//!
//! Covers:
//! 1. `default` mode halts leaves at `InReview` with `Pending` approvals and leaves target branch untouched.
//! 2. `turbo` mode automatically reviews pending approvals (`ai_summary`, `decided_by = turbo_reviewer:*`),
//!    merges all leaf worktree branches into the target branch, unlocks parent roll-up, and completes the run.
//! 3. Mid-run transition `default -> turbo` (`run.mode_changed` / `TurboSweepRun`) sweeps all pending leaf
//!    approvals, merges their branches, and completes parent roll-up.
//! 4. `continue` / `reject` recommendations enforce `MAX_TURBO_REVISIONS_PER_TASK` and escalate cleanly
//!    to human review without infinite retry loops.

use std::time::{Duration, Instant};

use chrono::Utc;
use serde_json::json;

use lokiro_core::{ApprovalKind, ApprovalRequest, ApprovalStatus, RunStatus, TaskStatus};
use lokiro_server::orchestrator::{
    ApprovalAiSummary, MAX_TURBO_REVISIONS_PER_TASK, SubmitApprovalSummaryInput,
    TurboReviewDecision, evaluate_turbo_approval_decision, submit_approval_summary,
};
use lokiro_server::state::OrchestratorCommand;

mod common;
use common::{
    TestEnv, api_get, api_patch, api_post, create_task_id, create_ws, create_ws_body, jid,
    wait_approvals, wait_run_status, wait_until,
};

const TURBO_TEST_TIMEOUT: Duration = Duration::from_secs(90);

async fn create_parent_with_two_worktree_leaves(
    env: &TestEnv,
    ws_id: &str,
    leaf_a_title: &str,
    leaf_b_title: &str,
) -> (String, String, String) {
    let parent_id = create_task_id(
        env.addr,
        ws_id,
        json!({
            "title": "Parent Rollup Feature",
            "description": "Integrate both leaf deliverables",
            "status": "backlog",
            "isolation_mode": "git_worktree",
            "approval_policy": "none",
            "write_scope": ["src/rollup/**"],
            "metadata": {
                "mock_write_file": {
                    "relative_path": "src/rollup/summary.txt",
                    "content": "parent rollup merged ok\n"
                }
            }
        }),
    )
    .await;

    let leaf_a_res = api_post(
        env.addr,
        &format!("/api/v1/tasks/{parent_id}/subtasks"),
        json!({
            "title": leaf_a_title,
            "description": "Implement leaf A in isolated worktree",
            "created_by_type": "agent",
            "created_by_id": "planner-test",
            "isolation_mode": "git_worktree",
            "approval_policy": "on_complete",
            "write_scope": ["src/leaf_a/**"],
            "metadata": {
                "mock_write_file": {
                    "relative_path": "src/leaf_a/mod.txt",
                    "content": "leaf A deliverable\n"
                }
            }
        }),
        201,
    )
    .await;
    let leaf_a_id = jid(&leaf_a_res["task"]);

    let leaf_b_res = api_post(
        env.addr,
        &format!("/api/v1/tasks/{parent_id}/subtasks"),
        json!({
            "title": leaf_b_title,
            "description": "Implement leaf B in isolated worktree",
            "created_by_type": "agent",
            "created_by_id": "planner-test",
            "isolation_mode": "git_worktree",
            "approval_policy": "on_complete",
            "write_scope": ["src/leaf_b/**"],
            "metadata": {
                "mock_write_file": {
                    "relative_path": "src/leaf_b/mod.txt",
                    "content": "leaf B deliverable\n"
                }
            }
        }),
        201,
    )
    .await;
    let leaf_b_id = jid(&leaf_b_res["task"]);

    (parent_id, leaf_a_id, leaf_b_id)
}

#[test]
fn evaluate_turbo_decision_enforces_approve_continue_cap_and_reject_escalation() {
    let approval = ApprovalRequest {
        id: "app-unit-1".to_string(),
        workspace_id: "ws-unit".to_string(),
        run_id: Some("run-unit".to_string()),
        task_id: Some("task-unit".to_string()),
        agent_id: Some("ag-unit".to_string()),
        kind: ApprovalKind::TaskCompletion,
        title: "Verify leaf".to_string(),
        description: "Leaf completion".to_string(),
        payload: json!({}),
        status: ApprovalStatus::Pending,
        decided_by: None,
        decision_note: None,
        created_at: Utc::now(),
        decided_at: None,
    };

    let approve_sum = ApprovalAiSummary {
        conclusion: "All tests pass cleanly.".to_string(),
        highlights: vec!["Added module".to_string()],
        verification: "cargo test passed".to_string(),
        risks: vec![],
        recommendation: "approve".to_string(),
        recommendation_reason: "Clean deliverable".to_string(),
        provider: "mock".to_string(),
        model: "local-summarizer".to_string(),
        generated_at: Utc::now().to_rfc3339(),
    };
    assert!(matches!(
        evaluate_turbo_approval_decision(&approve_sum, &approval, 0, true),
        TurboReviewDecision::Approve { .. }
    ));

    let continue_minor = ApprovalAiSummary {
        conclusion: "Mostly complete, minor doc polish suggested.".to_string(),
        highlights: vec![],
        verification: "Tests passed".to_string(),
        risks: vec!["Minor doc comment missing".to_string()],
        recommendation: "continue".to_string(),
        recommendation_reason: "Add brief doc comment".to_string(),
        provider: "mock".to_string(),
        model: "local-summarizer".to_string(),
        generated_at: Utc::now().to_rfc3339(),
    };
    assert!(matches!(
        evaluate_turbo_approval_decision(&continue_minor, &approval, 0, true),
        TurboReviewDecision::ContinueWithSupplement { .. }
    ));
    assert!(matches!(
        evaluate_turbo_approval_decision(
            &continue_minor,
            &approval,
            MAX_TURBO_REVISIONS_PER_TASK,
            true
        ),
        TurboReviewDecision::Approve { .. }
    ));

    let continue_fatal = ApprovalAiSummary {
        conclusion: "Compilation failed on target.".to_string(),
        highlights: vec![],
        verification: "build failed".to_string(),
        risks: vec!["Compilation failed with syntax error".to_string()],
        recommendation: "continue".to_string(),
        recommendation_reason: "Fix build failure".to_string(),
        provider: "mock".to_string(),
        model: "local-summarizer".to_string(),
        generated_at: Utc::now().to_rfc3339(),
    };
    assert!(matches!(
        evaluate_turbo_approval_decision(
            &continue_fatal,
            &approval,
            MAX_TURBO_REVISIONS_PER_TASK,
            true
        ),
        TurboReviewDecision::Escalate { .. }
    ));

    let reject_sum = ApprovalAiSummary {
        recommendation: "reject".to_string(),
        recommendation_reason: "Breaks API contract".to_string(),
        ..approve_sum
    };
    assert!(matches!(
        evaluate_turbo_approval_decision(&reject_sum, &approval, 0, true),
        TurboReviewDecision::Escalate { .. }
    ));
}

#[tokio::test]
async fn default_mode_holds_leaves_in_review_and_keeps_target_branch_unmerged() {
    let env = TestEnv::git("lokiro-default-mode").await;
    let ws_id = create_ws(env.addr, "default-mode-ws", &env.repo_dir, "git_worktree").await;
    let (parent_id, leaf_a_id, leaf_b_id) = create_parent_with_two_worktree_leaves(
        &env,
        &ws_id,
        "Leaf A Clean Module",
        "Leaf B Clean Module",
    )
    .await;

    let run_res = api_post(
        env.addr,
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        json!({
            "entry_task_ids": [parent_id],
            "dispatch_mock_agents": true
        }),
        201,
    )
    .await;
    let run_id = jid(&run_res["run"]);

    wait_run_status(env.addr, &run_id, TURBO_TEST_TIMEOUT, "waiting_approval").await;
    let pending = wait_approvals(
        env.addr,
        &ws_id,
        TURBO_TEST_TIMEOUT,
        "two pending leaf approvals in default mode",
        |arr| (arr.len() == 2).then(|| arr.to_vec()),
    )
    .await;
    assert_eq!(pending.len(), 2);

    // Give orchestrator a short beat to confirm default mode does NOT auto-approve.
    tokio::time::sleep(Duration::from_millis(250)).await;
    let run_after = env.srv.state.store.get_run(&run_id).await.unwrap();
    assert_eq!(run_after.status, RunStatus::WaitingApproval);
    assert_eq!(env.srv.state.store.get_task(&leaf_a_id).await.unwrap().status, TaskStatus::InReview);
    assert_eq!(env.srv.state.store.get_task(&leaf_b_id).await.unwrap().status, TaskStatus::InReview);
    assert_eq!(env.srv.state.store.get_task(&parent_id).await.unwrap().status, TaskStatus::Blocked);
    assert!(!env.repo_dir.join("src/leaf_a/mod.txt").exists(), "leaf A must remain unmerged in default mode");
    assert!(!env.repo_dir.join("src/leaf_b/mod.txt").exists(), "leaf B must remain unmerged in default mode");
}

#[tokio::test]
async fn turbo_mode_auto_reviews_merges_all_leaf_worktrees_and_completes_parent_rollup() {
    let env = TestEnv::git("lokiro-turbo-mode").await;
    let ws_id = create_ws(env.addr, "turbo-mode-ws", &env.repo_dir, "git_worktree").await;
    let (parent_id, leaf_a_id, leaf_b_id) = create_parent_with_two_worktree_leaves(
        &env,
        &ws_id,
        "Leaf A Feature Implementation",
        "Leaf B Feature Implementation",
    )
    .await;

    // Start run directly in Turbo mode via REST API (`run_mode: "turbo"`) with immediate mock dispatch.
    let run_res = api_post(
        env.addr,
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        json!({
            "entry_task_ids": [parent_id],
            "dispatch_mock_agents": true,
            "run_mode": "turbo"
        }),
        201,
    )
    .await;
    assert_eq!(run_res["run"]["run_mode"], "turbo");
    let run_id = jid(&run_res["run"]);

    // Wait for full autonomous completion (leaves + auto-review + merges + parent roll-up).
    wait_run_status(env.addr, &run_id, TURBO_TEST_TIMEOUT, "completed").await;

    assert_eq!(env.srv.state.store.get_task(&leaf_a_id).await.unwrap().status, TaskStatus::Done);
    assert_eq!(env.srv.state.store.get_task(&leaf_b_id).await.unwrap().status, TaskStatus::Done);
    assert_eq!(env.srv.state.store.get_task(&parent_id).await.unwrap().status, TaskStatus::Done);

    // Verify all leaf worktrees and parent roll-up changes landed on the target branch.
    assert_eq!(
        std::fs::read_to_string(env.repo_dir.join("src/leaf_a/mod.txt")).unwrap(),
        "leaf A deliverable\n"
    );
    assert_eq!(
        std::fs::read_to_string(env.repo_dir.join("src/leaf_b/mod.txt")).unwrap(),
        "leaf B deliverable\n"
    );
    assert_eq!(
        std::fs::read_to_string(env.repo_dir.join("src/rollup/summary.txt")).unwrap(),
        "parent rollup merged ok\n"
    );

    // Verify every leaf approval has persisted `ai_summary` and `decided_by = turbo_reviewer:*`.
    let approvals = env.srv.state.store.list_approvals(&ws_id, None).await.unwrap();
    let leaf_approvals: Vec<_> = approvals
        .iter()
        .filter(|a| a.run_id.as_deref() == Some(run_id.as_str()) && a.kind == ApprovalKind::TaskCompletion)
        .collect();
    assert!(leaf_approvals.len() >= 2, "expected leaf completion approvals: {leaf_approvals:?}");
    for app in &leaf_approvals {
        assert_eq!(app.status, ApprovalStatus::Approved);
        assert!(
            app.decided_by.as_deref().is_some_and(|d| d.starts_with("turbo_reviewer:")),
            "expected turbo_reviewer:* decided_by, got {:?}",
            app.decided_by
        );
        assert!(
            app.payload.get("ai_summary").and_then(|v| v.get("conclusion")).is_some(),
            "expected persisted ai_summary on approval {}",
            app.id
        );
    }

    // Verify Turbo audit trail events were emitted.
    let timeline = api_get(env.addr, &format!("/api/v1/runs/{run_id}/timeline?limit=200")).await;
    let events = timeline.as_array().unwrap();
    assert!(events.iter().any(|e| e["event_type"] == "turbo.review_started"));
    assert!(
        events
            .iter()
            .filter(|e| e["event_type"] == "turbo.review_decided" && e["payload"]["decision"] == "approve")
            .count()
            >= 2
    );
}

#[tokio::test]
async fn mid_run_switch_from_default_to_turbo_sweeps_pending_approvals_and_completes_run() {
    let env = TestEnv::git("lokiro-switch-turbo").await;
    let ws_id = create_ws(env.addr, "switch-turbo-ws", &env.repo_dir, "git_worktree").await;
    let (parent_id, leaf_a_id, leaf_b_id) = create_parent_with_two_worktree_leaves(
        &env,
        &ws_id,
        "Leaf A Queued Branch",
        "Leaf B Queued Branch",
    )
    .await;

    // 1. Run starts in `default` mode and pauses at `waiting_approval` with 2 pending leaf approvals.
    let run_res = api_post(
        env.addr,
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        json!({
            "entry_task_ids": [parent_id],
            "dispatch_mock_agents": true
        }),
        201,
    )
    .await;
    let run_id = jid(&run_res["run"]);

    wait_run_status(env.addr, &run_id, TURBO_TEST_TIMEOUT, "waiting_approval").await;
    wait_approvals(
        env.addr,
        &ws_id,
        TURBO_TEST_TIMEOUT,
        "two pending leaf approvals before switch",
        |arr| (arr.len() == 2).then_some(()),
    )
    .await;
    assert!(!env.repo_dir.join("src/leaf_a/mod.txt").exists());
    assert!(!env.repo_dir.join("src/leaf_b/mod.txt").exists());

    // 2. Switch mid-run from `default` to `turbo` via the real REST endpoint `PATCH /api/v1/runs/{id}/mode`.
    let patched = api_patch(
        env.addr,
        &format!("/api/v1/runs/{run_id}/mode"),
        json!({ "run_mode": "turbo", "actor": "human_director" }),
        200,
    )
    .await;
    assert_eq!(patched["run_mode"], "turbo");

    // 3. Orchestrator automatically sweeps all pending approvals, merges both branches, and completes roll-up.
    wait_run_status(env.addr, &run_id, TURBO_TEST_TIMEOUT, "completed").await;
    assert_eq!(env.srv.state.store.get_task(&leaf_a_id).await.unwrap().status, TaskStatus::Done);
    assert_eq!(env.srv.state.store.get_task(&leaf_b_id).await.unwrap().status, TaskStatus::Done);
    assert_eq!(env.srv.state.store.get_task(&parent_id).await.unwrap().status, TaskStatus::Done);
    assert_eq!(
        std::fs::read_to_string(env.repo_dir.join("src/leaf_a/mod.txt")).unwrap(),
        "leaf A deliverable\n"
    );
    assert_eq!(
        std::fs::read_to_string(env.repo_dir.join("src/leaf_b/mod.txt")).unwrap(),
        "leaf B deliverable\n"
    );
}

#[tokio::test]
async fn turbo_continue_respects_revision_cap_and_reject_escalates_without_looping() {
    // Part A: `continue` triggers at most MAX_TURBO_REVISIONS_PER_TASK revision pass(es),
    // then escalates persistent error findings cleanly without looping.
    {
        let env = TestEnv::git("lokiro-turbo-continue-cap").await;
        let ws_id = create_ws(env.addr, "turbo-cap-ws", &env.repo_dir, "git_worktree").await;
        // Including "error" in the task title causes mock handoff summary fallback to flag an error
        // risk and recommend `continue`, deterministically exercising the revision cap -> escalate flow.
        let leaf_id = create_task_id(
            env.addr,
            &ws_id,
            json!({
                "title": "Leaf with persistent build error",
                "description": "Simulates persistent error keyword in deliverable",
                "status": "ready",
                "created_by_type": "agent",
                "created_by_id": "planner-test",
                "isolation_mode": "git_worktree",
                "approval_policy": "on_complete",
                "write_scope": ["src/err/**"],
                "metadata": {
                    "mock_write_file": {
                        "relative_path": "src/err/file.txt",
                        "content": "unverified error output\n"
                    }
                }
            }),
        )
        .await;

        let run_res = api_post(
            env.addr,
            &format!("/api/v1/workspaces/{ws_id}/runs"),
            json!({
                "entry_task_ids": [leaf_id],
                "dispatch_mock_agents": true,
                "run_mode": "turbo"
            }),
            201,
        )
        .await;
        assert_eq!(run_res["run"]["run_mode"], "turbo");
        let run_id = jid(&run_res["run"]);

        // Wait until escalation occurs after 1 automated supplement revision pass.
        wait_until(TURBO_TEST_TIMEOUT, "turbo continue cap escalation", || {
            let store = env.srv.state.store.clone();
            let ws = ws_id.clone();
            let rid = run_id.clone();
            async move {
                let events = store
                    .list_timeline(&ws, Some(&rid), None, None, Some(200))
                    .await
                    .map_err(|e| e.to_string())?;
                let continues = events
                    .iter()
                    .filter(|e| e.event_type == "turbo.review_decided" && e.payload["decision"] == "continue")
                    .count();
                let escalations = events
                    .iter()
                    .filter(|e| e.event_type == "turbo.review_escalated")
                    .count();
                if continues == MAX_TURBO_REVISIONS_PER_TASK && escalations == 1 {
                    Ok(())
                } else {
                    Err(format!("continues={continues}, escalations={escalations}"))
                }
            }
        })
        .await;

        let pending = env.srv.state.store.list_approvals(&ws_id, Some(ApprovalStatus::Pending)).await.unwrap();
        assert_eq!(pending.len(), 1, "escalated approval must remain Pending for human review");
        assert!(env.srv.state.is_turbo_approval_escalated(&pending[0].id).await);
        assert!(!env.repo_dir.join("src/err/file.txt").exists(), "escalated worktree must not be auto-merged");

        // Triggering an extra sweep must NOT re-review or loop on the escalated approval.
        let started_before = env
            .srv
            .state
            .store
            .list_timeline(&ws_id, Some(&run_id), None, Some("turbo.review_started"), Some(100))
            .await
            .unwrap()
            .len();
        env.srv
            .state
            .orchestrator_tx
            .send(OrchestratorCommand::TurboSweepRun { run_id: run_id.clone() })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(250)).await;
        let started_after = env
            .srv
            .state
            .store
            .list_timeline(&ws_id, Some(&run_id), None, Some("turbo.review_started"), Some(100))
            .await
            .unwrap()
            .len();
        assert_eq!(started_before, started_after, "escalated approval must never be re-reviewed in a loop");
    }

    // Part B: Explicit `reject` recommendation escalates immediately without merging or revising.
    {
        let env = TestEnv::git("lokiro-turbo-reject").await;
        let ws_id = create_ws(env.addr, "turbo-reject-ws", &env.repo_dir, "git_worktree").await;
        let leaf_id = create_task_id(
            env.addr,
            &ws_id,
            json!({
                "title": "Leaf Rejected By Reviewer",
                "description": "Will receive reject recommendation",
                "status": "ready",
                "created_by_type": "agent",
                "created_by_id": "planner-test",
                "isolation_mode": "git_worktree",
                "approval_policy": "on_complete",
                "write_scope": ["src/rej/**"],
                "metadata": {
                    "mock_write_file": {
                        "relative_path": "src/rej/file.txt",
                        "content": "bad change\n"
                    }
                }
            }),
        )
        .await;

        let run_res = api_post(
            env.addr,
            &format!("/api/v1/workspaces/{ws_id}/runs"),
            json!({
                "entry_task_ids": [leaf_id],
                "dispatch_mock_agents": true
            }),
            201,
        )
        .await;
        let run_id = jid(&run_res["run"]);

        wait_run_status(env.addr, &run_id, TURBO_TEST_TIMEOUT, "waiting_approval").await;
        let pending = wait_approvals(
            env.addr,
            &ws_id,
            TURBO_TEST_TIMEOUT,
            "pending leaf approval for reject test",
            |arr| (arr.len() == 1).then(|| arr.to_vec()),
        )
        .await;
        let app_id = jid(&pending[0]);

        // Attach a `reject` AI summary before switching to Turbo mode.
        submit_approval_summary(
            &env.srv.state,
            &app_id,
            SubmitApprovalSummaryInput {
                conclusion: "Change violates invariant and must be rejected.".to_string(),
                highlights: vec![],
                verification: Some("failed invariant check".to_string()),
                risks: vec!["Violates core invariant".to_string()],
                recommendation: Some("reject".to_string()),
                recommendation_reason: Some("Must not be merged automatically".to_string()),
                provider: Some("mock".to_string()),
                model: Some("reviewer-v1".to_string()),
            },
        )
        .await
        .unwrap();

        let patched = api_patch(
            env.addr,
            &format!("/api/v1/runs/{run_id}/mode"),
            json!({ "run_mode": "turbo", "actor": "human_director" }),
            200,
        )
        .await;
        assert_eq!(patched["run_mode"], "turbo");

        let deadline = Instant::now() + TURBO_TEST_TIMEOUT;
        loop {
            if env.srv.state.is_turbo_approval_escalated(&app_id).await {
                break;
            }
            assert!(Instant::now() < deadline, "timed out waiting for reject escalation");
            tokio::time::sleep(Duration::from_millis(30)).await;
        }

        let app_after = env.srv.state.store.get_approval(&app_id).await.unwrap();
        assert_eq!(app_after.status, ApprovalStatus::Pending, "rejected recommendation must stay Pending for human");
        assert!(!env.repo_dir.join("src/rej/file.txt").exists(), "rejected worktree must not be merged");

        let escalated_events = env
            .srv
            .state
            .store
            .list_timeline(&ws_id, Some(&run_id), None, Some("turbo.review_escalated"), Some(20))
            .await
            .unwrap();
        assert_eq!(escalated_events.len(), 1);
        assert_eq!(escalated_events[0].payload["approval_id"], app_id);
    }
}

#[tokio::test]
async fn workspace_default_turbo_inheritance_and_switch_back_to_default_holds_approvals() {
    // Part A: Workspace `default_run_mode: "turbo"` is inherited by `POST /runs` when `run_mode` is omitted.
    {
        let env = TestEnv::git("lokiro-ws-turbo-inherit").await;
        let ws_id = create_ws_body(
            env.addr,
            json!({
                "name": "ws-turbo-inherit",
                "root_path": env.repo_dir.to_string_lossy(),
                "default_isolation": "git_worktree",
                "default_run_mode": "turbo"
            }),
        )
        .await;
        let (parent_id, leaf_a_id, leaf_b_id) = create_parent_with_two_worktree_leaves(
            &env,
            &ws_id,
            "Inherited Turbo Leaf A",
            "Inherited Turbo Leaf B",
        )
        .await;

        let run_res = api_post(
            env.addr,
            &format!("/api/v1/workspaces/{ws_id}/runs"),
            json!({
                "entry_task_ids": [parent_id],
                "dispatch_mock_agents": true
            }),
            201,
        )
        .await;
        assert_eq!(run_res["run"]["run_mode"], "turbo");
        let run_id = jid(&run_res["run"]);

        wait_run_status(env.addr, &run_id, TURBO_TEST_TIMEOUT, "completed").await;
        assert_eq!(env.srv.state.store.get_task(&leaf_a_id).await.unwrap().status, TaskStatus::Done);
        assert_eq!(env.srv.state.store.get_task(&leaf_b_id).await.unwrap().status, TaskStatus::Done);
        assert_eq!(env.srv.state.store.get_task(&parent_id).await.unwrap().status, TaskStatus::Done);
        assert_eq!(
            std::fs::read_to_string(env.repo_dir.join("src/leaf_a/mod.txt")).unwrap(),
            "leaf A deliverable\n"
        );
        assert_eq!(
            std::fs::read_to_string(env.repo_dir.join("src/leaf_b/mod.txt")).unwrap(),
            "leaf B deliverable\n"
        );
    }

    // Part B: Switching an active Turbo run back to `default` via `PATCH /runs/{id}/mode`
    // immediately disables automated approval and holds leaves in `InReview`.
    {
        let env = TestEnv::git("lokiro-turbo-to-default").await;
        let ws_id = create_ws(env.addr, "turbo-to-default-ws", &env.repo_dir, "git_worktree").await;
        let (parent_id, leaf_a_id, leaf_b_id) = create_parent_with_two_worktree_leaves(
            &env,
            &ws_id,
            "Reverted Leaf A",
            "Reverted Leaf B",
        )
        .await;

        let run_res = api_post(
            env.addr,
            &format!("/api/v1/workspaces/{ws_id}/runs"),
            json!({
                "entry_task_ids": [parent_id],
                "dispatch_mock_agents": false,
                "run_mode": "turbo"
            }),
            201,
        )
        .await;
        assert_eq!(run_res["run"]["run_mode"], "turbo");
        let run_id = jid(&run_res["run"]);

        let patched = api_patch(
            env.addr,
            &format!("/api/v1/runs/{run_id}/mode"),
            json!({ "run_mode": "default", "actor": "human_director" }),
            200,
        )
        .await;
        assert_eq!(patched["run_mode"], "default");
        assert!(!env.srv.state.is_run_turbo_enabled(&run_id).await);

        let _ = api_post(env.addr, &format!("/api/v1/runs/{run_id}/dispatch-mock"), json!({}), 200).await;
        wait_run_status(env.addr, &run_id, TURBO_TEST_TIMEOUT, "waiting_approval").await;
        let pending = wait_approvals(
            env.addr,
            &ws_id,
            TURBO_TEST_TIMEOUT,
            "two pending leaf approvals after switching turbo -> default",
            |arr| (arr.len() == 2).then(|| arr.to_vec()),
        )
        .await;
        assert_eq!(pending.len(), 2);
        tokio::time::sleep(Duration::from_millis(250)).await;

        assert_eq!(env.srv.state.store.get_task(&leaf_a_id).await.unwrap().status, TaskStatus::InReview);
        assert_eq!(env.srv.state.store.get_task(&leaf_b_id).await.unwrap().status, TaskStatus::InReview);
        assert!(!env.repo_dir.join("src/leaf_a/mod.txt").exists());
        assert!(!env.repo_dir.join("src/leaf_b/mod.txt").exists());
    }
}
