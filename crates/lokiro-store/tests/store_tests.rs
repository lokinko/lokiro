use std::sync::Arc;

use chrono::Utc;
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;

use lokiro_core::{
    AgentInfo, AgentProvider, AgentStatus, AgentTransport, ApprovalPolicy, ApprovalStatus,
    CompileOptions, ConnectorProfile, DiscoveryPolicy, EdgeKind, IsolationMode, LokiroError,
    MasterContextDoc, PatchStatus, ReasoningEffort, RunStatus, TaskAuthorType, TaskEdge,
    TaskNode, TaskStatus, Workspace, compile_workflow,
};
use lokiro_store::{
    ConnectorProfilePatch, CreateSubtaskInput, Store, TaskUpdatePatch, WorkspaceUpdatePatch,
};

fn make_workspace(id: &str, root: &str) -> Workspace {
    let now = Utc::now();
    Workspace {
        id: id.to_string(),
        name: format!("Workspace {id}"),
        root_path: root.to_string(),
        description: Some("Test workspace".to_string()),
        default_isolation: IsolationMode::SharedLock,
        antigravity_project_id: None,
        created_at: now,
        updated_at: now,
    }
}

fn make_agent(id: &str, ws_id: &str) -> AgentInfo {
    let now = Utc::now();
    AgentInfo {
        id: id.to_string(),
        workspace_id: ws_id.to_string(),
        name: format!("Agent {id}"),
        provider: AgentProvider::Codex,
        transport: AgentTransport::McpStreamableHttp,
        status: AgentStatus::Idle,
        capabilities: vec!["rust".to_string()],
        current_task_id: None,
        last_heartbeat_at: now,
        metadata: json!({}),
        registered_at: now,
    }
}

fn make_task(
    id: &str,
    ws_id: &str,
    status: TaskStatus,
    isolation: IsolationMode,
    scope: &[&str],
) -> TaskNode {
    let now = Utc::now();
    TaskNode {
        id: id.to_string(),
        workspace_id: ws_id.to_string(),
        title: format!("Task {id}"),
        description: format!("Desc {id}"),
        status,
        priority: 10,
        isolation_mode: isolation,
        approval_policy: ApprovalPolicy::None,
        discovery_policy: DiscoveryPolicy::default(),
        write_scope: scope.iter().map(|s| (*s).to_string()).collect(),
        read_scope: Vec::new(),
        context_doc_ids: Vec::new(),
        assigned_agent_id: None,
        preferred_provider: None,
        created_by_type: TaskAuthorType::Human,
        created_by_id: "human_director".to_string(),
        parent_task_id: None,
        kanban_column: "ready".to_string(),
        position_x: 0.0,
        position_y: 0.0,
        version: 1,
        metadata: json!({}),
        created_at: now,
        updated_at: now,
    }
}

#[tokio::test]
async fn in_memory_migrations_and_crud_work() {
    let store = Store::in_memory().await.unwrap();
    let table_names: Vec<String> = sqlx::query(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE '_sqlx%' ORDER BY name",
    )
    .fetch_all(store.pool())
    .await
    .unwrap()
    .into_iter()
    .map(|r| r.get("name"))
    .collect();

    assert!(table_names.contains(&"workspaces".to_string()));
    assert!(table_names.contains(&"master_context_docs".to_string()));
    assert!(table_names.contains(&"master_context_revisions".to_string()));
    assert!(table_names.contains(&"context_patch_proposals".to_string()));
    assert!(table_names.contains(&"tasks".to_string()));
    assert!(table_names.contains(&"task_edges".to_string()));
    assert!(table_names.contains(&"workflow_runs".to_string()));
    assert!(table_names.contains(&"run_steps".to_string()));
    assert!(table_names.contains(&"agents".to_string()));
    assert!(table_names.contains(&"file_leases".to_string()));
    assert!(table_names.contains(&"discussion_channels".to_string()));
    assert!(table_names.contains(&"discussion_messages".to_string()));
    assert!(table_names.contains(&"approvals".to_string()));
    assert!(table_names.contains(&"audit_events".to_string()));

    let ws = store
        .create_workspace(make_workspace("ws-1", "/tmp/repo-crud"))
        .await
        .unwrap();
    assert_eq!(store.get_workspace(&ws.id).await.unwrap().name, ws.name);

    let t1 = store
        .create_task(make_task(
            "t1",
            "ws-1",
            TaskStatus::Ready,
            IsolationMode::SharedLock,
            &["src/**"],
        ))
        .await
        .unwrap();
    let updated = store
        .update_task(
            &t1.id,
            TaskUpdatePatch {
                title: Some("Updated T1".to_string()),
                expected_version: Some(1),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(updated.version, 2);
    assert_eq!(updated.title, "Updated T1");

    // Stale expected_version fails with Conflict
    let conflict = store
        .update_task(
            &t1.id,
            TaskUpdatePatch {
                title: Some("Stale".to_string()),
                expected_version: Some(1),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(conflict, LokiroError::Conflict(_)));
}

#[tokio::test]
async fn concurrent_claim_task_atomic_has_single_winner() {
    let temp_dir = std::env::temp_dir().join(format!("lokiro-race-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let db_path = temp_dir.join("lokiro.db");

    let store = Arc::new(Store::connect_path(&db_path).await.unwrap());
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(mode.to_lowercase(), "wal");

    store
        .create_workspace(make_workspace("ws-race", "/tmp/race"))
        .await
        .unwrap();
    store
        .create_task(make_task(
            "target-task",
            "ws-race",
            TaskStatus::Ready,
            IsolationMode::SharedLock,
            &["crates/lokiro-core/**"],
        ))
        .await
        .unwrap();

    let agent_count = 8;
    for i in 0..agent_count {
        store
            .register_agent(make_agent(&format!("agent-{i}"), "ws-race"))
            .await
            .unwrap();
    }

    let mut handles = Vec::with_capacity(agent_count);
    for i in 0..agent_count {
        let s = Arc::clone(&store);
        handles.push(tokio::spawn(async move {
            s.claim_task_atomic(
                "ws-race",
                None,
                "target-task",
                &format!("agent-{i}"),
                Some(300),
            )
            .await
        }));
    }

    let mut winners = 0usize;
    let mut conflicts = 0usize;
    for h in handles {
        match h.await.unwrap() {
            Ok(claimed) => {
                winners += 1;
                assert_eq!(claimed.task.status, TaskStatus::Claimed);
                assert_eq!(claimed.leases.len(), 1);
            }
            Err(LokiroError::Conflict(_)) => conflicts += 1,
            Err(other) => panic!("unexpected error in race: {other:?}"),
        }
    }

    assert_eq!(winners, 1);
    assert_eq!(conflicts, agent_count - 1);

    drop(store);
    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[tokio::test]
async fn claim_task_atomic_enforces_overlapping_file_leases() {
    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-lease", "/tmp/lease"))
        .await
        .unwrap();
    store
        .register_agent(make_agent("a1", "ws-lease"))
        .await
        .unwrap();
    store
        .register_agent(make_agent("a2", "ws-lease"))
        .await
        .unwrap();

    store
        .create_task(make_task(
            "t1",
            "ws-lease",
            TaskStatus::Ready,
            IsolationMode::SharedLock,
            &["crates/lokiro-core/**"],
        ))
        .await
        .unwrap();
    store
        .create_task(make_task(
            "t2",
            "ws-lease",
            TaskStatus::Ready,
            IsolationMode::SharedLock,
            &["crates/lokiro-core/src/compiler.rs"],
        ))
        .await
        .unwrap();

    // Agent 1 claims t1 -> acquires exclusive lease on crates/lokiro-core/**
    store
        .claim_task_atomic("ws-lease", None, "t1", "a1", Some(300))
        .await
        .unwrap();

    // Agent 2 tries to claim overlapping t2 -> rejected with LeaseDenied
    let err = store
        .claim_task_atomic("ws-lease", None, "t2", "a2", Some(300))
        .await
        .unwrap_err();
    assert!(matches!(err, LokiroError::LeaseDenied(_)));

    // After Agent 1 submits handoff, t1's leases are released and Agent 2 can claim t2
    store
        .submit_task_handoff("ws-lease", None, "t1", "a1", "Completed t1", None, false)
        .await
        .unwrap();

    let claimed_t2 = store
        .claim_task_atomic("ws-lease", None, "t2", "a2", Some(300))
        .await
        .unwrap();
    assert_eq!(claimed_t2.task.status, TaskStatus::Claimed);
}

#[tokio::test]
async fn optimistic_context_version_conflict_supersedes_stale_proposal() {
    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-ctx", "/tmp/ctx"))
        .await
        .unwrap();
    store
        .register_agent(make_agent("agent-doc", "ws-ctx"))
        .await
        .unwrap();

    let now = Utc::now();
    let doc = store
        .create_context_doc(
            MasterContextDoc {
                id: "doc-1".to_string(),
                workspace_id: "ws-ctx".to_string(),
                slug: "architecture".to_string(),
                title: "Architecture".to_string(),
                content: "v1 content".to_string(),
                version: 1,
                pinned: true,
                tags: vec!["core".to_string()],
                updated_by: "human".to_string(),
                created_at: now,
                updated_at: now,
            },
            "initial doc",
        )
        .await
        .unwrap();

    let (proposal, _approval) = store
        .propose_context_patch(
            "ws-ctx",
            &doc.id,
            1,
            "agent proposed content",
            "add section",
            "needed for compiler",
            Some("agent-doc"),
            None,
        )
        .await
        .unwrap();
    assert_eq!(proposal.status, PatchStatus::Pending);

    // Human edits doc concurrently, bumping version to 2
    let (updated_doc, rev2) = store
        .apply_context_revision(&doc.id, 1, "human v2 content", "human edit", "human", None)
        .await
        .unwrap();
    assert_eq!(updated_doc.version, 2);
    assert_eq!(rev2.version, 2);

    // Resolving the stale v1 proposal must fail with Conflict and mark it Superseded
    let err = store
        .resolve_context_patch(&proposal.id, true, "human", Some("ok"))
        .await
        .unwrap_err();
    assert!(matches!(err, LokiroError::Conflict(_)));

    let stale = store.get_context_proposal(&proposal.id).await.unwrap();
    assert_eq!(stale.status, PatchStatus::Superseded);
}

#[tokio::test]
async fn run_wave_progression_approvals_human_interjection_and_audit_ordering() {
    let store = Store::in_memory().await.unwrap();
    let mut rx = store.subscribe_audit();

    store
        .create_workspace(make_workspace("ws-run", "/tmp/run"))
        .await
        .unwrap();
    store
        .register_agent(make_agent("worker", "ws-run"))
        .await
        .unwrap();

    let t1 = make_task("t1", "ws-run", TaskStatus::Ready, IsolationMode::SharedLock, &["a/**"]);
    let mut t2 = make_task("t2", "ws-run", TaskStatus::Backlog, IsolationMode::SharedLock, &["b/**"]);
    t2.approval_policy = ApprovalPolicy::OnComplete;
    store.create_task(t1.clone()).await.unwrap();
    store.create_task(t2.clone()).await.unwrap();

    let edge = TaskEdge {
        id: "e1".to_string(),
        workspace_id: "ws-run".to_string(),
        from_task_id: "t1".to_string(),
        to_task_id: "t2".to_string(),
        kind: EdgeKind::HardDependency,
        condition: None,
        created_at: Utc::now(),
    };
    store.create_edge(edge.clone()).await.unwrap();

    let plan = compile_workflow(
        &[t1, t2],
        &[edge],
        &["t1".to_string()],
        &CompileOptions {
            entry_task_ids: vec!["t1".to_string()],
            max_parallel_per_wave: None,
            include_pinned_context: true,
        },
    )
    .unwrap();

    let (run, steps, channels) = store
        .start_run("ws-run", plan, "human-director")
        .await
        .unwrap();
    assert_eq!(run.status, RunStatus::Running);
    assert_eq!(run.current_wave, 0);
    // Unified Bottom-Up: Wave 0 = leaf t2 (Ready), Wave 1 = parent t1 (Blocked)
    assert_eq!(steps[0].task_id, "t2");
    assert_eq!(steps[0].status, TaskStatus::Ready);
    assert_eq!(steps[1].task_id, "t1");
    assert_eq!(steps[1].status, TaskStatus::Blocked);
    assert!(!channels.is_empty());

    // Human Director can post interjection in any channel
    let ch = &channels[0];
    let msg = store
        .post_human_interjection(&ch.id, "Director", "Prioritize safety.", None)
        .await
        .unwrap();
    assert_eq!(msg.content, "Prioritize safety.");

    // Worker claims Wave 0 leaf (t2) and hands off -> InReview + ApprovalRequest
    let claimed0 = store
        .claim_next_ready_task("ws-run", Some(&run.id), "worker", None, Some(120))
        .await
        .unwrap()
        .expect("t2 should be claimed");
    assert_eq!(claimed0.task.id, "t2");

    let handoff2 = store
        .submit_task_handoff("ws-run", Some(&run.id), "t2", "worker", "t2 ready", None, false)
        .await
        .unwrap();
    assert_eq!(handoff2.task_status, TaskStatus::InReview);
    let approval_id = handoff2.approval_id.expect("approval should be created");

    // Human confirms leaf t2 -> Wave 1 parent t1 unlocks to Ready!
    let resolved = store
        .resolve_approval(&approval_id, true, "Director", Some("LGTM"))
        .await
        .unwrap();
    assert_eq!(resolved.status, ApprovalStatus::Approved);

    let run_mid = store.get_run(&run.id).await.unwrap();
    assert_eq!(run_mid.current_wave, 1);

    // Worker claims and finishes Wave 1 parent t1 -> workflow run completes
    let claimed1 = store
        .claim_task_atomic("ws-run", Some(&run.id), "t1", "worker", Some(120))
        .await
        .unwrap();
    assert_eq!(claimed1.task.id, "t1");

    let handoff1 = store
        .submit_task_handoff(
            "ws-run",
            Some(&run.id),
            "t1",
            "worker",
            "t1 finished",
            Some("1 file changed"),
            false,
        )
        .await
        .unwrap();
    assert_eq!(handoff1.task_status, TaskStatus::Done);

    let run_done = store.get_run(&run.id).await.unwrap();
    assert_eq!(run_done.status, RunStatus::Completed);

    // Audit timeline is strictly ordered by seq and matches broadcast events
    let timeline = store
        .list_timeline("ws-run", None, None, None, Some(100))
        .await
        .unwrap();
    assert!(!timeline.is_empty());
    for pair in timeline.windows(2) {
        assert!(pair[0].seq < pair[1].seq);
    }

    let mut broadcasted = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        broadcasted.push(ev);
    }
    assert_eq!(broadcasted.len(), timeline.len());
    assert_eq!(
        broadcasted.iter().map(|e| e.seq).collect::<Vec<_>>(),
        timeline.iter().map(|e| e.seq).collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn connector_profiles_crud_persists_model_and_effort() {
    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-conn", "/tmp/conn"))
        .await
        .unwrap();

    let now = Utc::now();
    let created = store
        .create_connector_profile(ConnectorProfile {
            id: "prof-1".to_string(),
            workspace_id: "ws-conn".to_string(),
            name: "Codex High Reviewer".to_string(),
            provider: AgentProvider::Codex,
            transport: AgentTransport::McpStreamableHttp,
            model: Some("codex/gpt-6.2-sol".to_string()),
            effort: Some(ReasoningEffort::High),
            roles: vec!["reviewer".to_string(), "backend".to_string()],
            mcp_server_name: "lokiro".to_string(),
            custom_mcp_url: None,
            extra_config: json!({"sandbox": "workspace-write"}),
            enabled: true,
            created_at: now,
            updated_at: now,
        })
        .await
        .unwrap();
    assert_eq!(created.model.as_deref(), Some("codex/gpt-6.2-sol"));
    assert_eq!(created.effort, Some(ReasoningEffort::High));

    let list = store.list_connector_profiles("ws-conn").await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].roles, vec!["reviewer", "backend"]);

    let updated = store
        .update_connector_profile(
            "prof-1",
            ConnectorProfilePatch {
                model: Some(Some("o3".to_string())),
                effort: Some(Some(ReasoningEffort::XHigh)),
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(updated.model.as_deref(), Some("o3"));
    assert_eq!(updated.effort, Some(ReasoningEffort::XHigh));
    assert!(!updated.enabled);

    store.delete_connector_profile("prof-1").await.unwrap();
    assert!(store.list_connector_profiles("ws-conn").await.unwrap().is_empty());
}

#[tokio::test]
async fn subtask_guardrails_max_three_per_layer_and_single_agent_layer() {
    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-hier", "/tmp/hier"))
        .await
        .unwrap();

    let human_root = make_task(
        "human-root",
        "ws-hier",
        TaskStatus::Ready,
        IsolationMode::SharedLock,
        &["src/**"],
    );
    store.create_task(human_root).await.unwrap();

    // Agent can create up to 3 child subtasks under a human-created node
    let mut created_ids = Vec::new();
    for idx in 1..=3 {
        let res = store
            .create_subtask(CreateSubtaskInput {
                workspace_id: "ws-hier".to_string(),
                parent_task_id: "human-root".to_string(),
                title: format!("Leaf Case {idx}"),
                description: format!("Optimize leaf case {idx}"),
                created_by_type: TaskAuthorType::Agent,
                created_by_id: "planner-agent".to_string(),
                priority: None,
                isolation_mode: Some(IsolationMode::GitWorktree),
                approval_policy: None,
                write_scope: vec![format!("src/case_{idx}.rs")],
                read_scope: Vec::new(),
                preferred_provider: Some(AgentProvider::Antigravity),
                edge_kind: None,
                metadata: None,
            })
            .await
            .unwrap();
        assert_eq!(res.task.created_by_type, TaskAuthorType::Agent);
        assert_eq!(res.task.parent_task_id.as_deref(), Some("human-root"));
        assert_eq!(res.task.approval_policy, ApprovalPolicy::OnComplete);
        assert_eq!(res.remaining_child_slots, 3 - idx);
        created_ids.push(res.task.id);
    }

    // 4th child under the same parent is forbidden
    let err_4th = store
        .create_subtask(CreateSubtaskInput {
            workspace_id: "ws-hier".to_string(),
            parent_task_id: "human-root".to_string(),
            title: "Leaf Case 4".to_string(),
            description: "Should fail".to_string(),
            created_by_type: TaskAuthorType::Agent,
            created_by_id: "planner-agent".to_string(),
            priority: None,
            isolation_mode: None,
            approval_policy: None,
            write_scope: Vec::new(),
            read_scope: Vec::new(),
            preferred_provider: None,
            edge_kind: None,
            metadata: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(err_4th, LokiroError::PolicyViolation(_)));

    // Agent cannot create a child beneath an agent-created node
    let err_nested = store
        .create_subtask(CreateSubtaskInput {
            workspace_id: "ws-hier".to_string(),
            parent_task_id: created_ids[0].clone(),
            title: "Grandchild Case".to_string(),
            description: "Should fail because parent is agent-created".to_string(),
            created_by_type: TaskAuthorType::Agent,
            created_by_id: "planner-agent".to_string(),
            priority: None,
            isolation_mode: None,
            approval_policy: None,
            write_scope: Vec::new(),
            read_scope: Vec::new(),
            preferred_provider: None,
            edge_kind: None,
            metadata: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(err_nested, LokiroError::PolicyViolation(_)));
}

#[tokio::test]
async fn bottom_up_run_requires_human_confirmation_on_every_leaf_before_parent_unlocks() {
    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-bu", "/tmp/bu"))
        .await
        .unwrap();
    store.register_agent(make_agent("w-bu", "ws-bu")).await.unwrap();

    let mut root = make_task(
        "root",
        "ws-bu",
        TaskStatus::Ready,
        IsolationMode::SharedLock,
        &["src/root.rs"],
    );
    root.approval_policy = ApprovalPolicy::None;
    store.create_task(root).await.unwrap();

    // Create 2 leaf cases with ApprovalPolicy::None explicitly to verify compiler flag
    // `require_human_confirm_leaf_cases: true` still forces Human Confirmation Gate!
    let c1 = store
        .create_subtask(CreateSubtaskInput {
            workspace_id: "ws-bu".to_string(),
            parent_task_id: "root".to_string(),
            title: "Leaf 1".to_string(),
            description: "Leaf optimization 1".to_string(),
            created_by_type: TaskAuthorType::Agent,
            created_by_id: "planner".to_string(),
            priority: None,
            isolation_mode: Some(IsolationMode::GitWorktree),
            approval_policy: Some(ApprovalPolicy::None),
            write_scope: vec!["src/l1.rs".to_string()],
            read_scope: Vec::new(),
            preferred_provider: None,
            edge_kind: None,
            metadata: None,
        })
        .await
        .unwrap();
    let c2 = store
        .create_subtask(CreateSubtaskInput {
            workspace_id: "ws-bu".to_string(),
            parent_task_id: "root".to_string(),
            title: "Leaf 2".to_string(),
            description: "Leaf optimization 2".to_string(),
            created_by_type: TaskAuthorType::Agent,
            created_by_id: "planner".to_string(),
            priority: None,
            isolation_mode: Some(IsolationMode::GitWorktree),
            approval_policy: Some(ApprovalPolicy::None),
            write_scope: vec!["src/l2.rs".to_string()],
            read_scope: Vec::new(),
            preferred_provider: None,
            edge_kind: None,
            metadata: None,
        })
        .await
        .unwrap();

    let tasks = store.list_tasks("ws-bu", None).await.unwrap();
    let edges = store.list_edges("ws-bu").await.unwrap();
    let plan = compile_workflow(
        &tasks,
        &edges,
        &["root".to_string()],
        &CompileOptions {
            entry_task_ids: vec!["root".to_string()],
            max_parallel_per_wave: None,
            include_pinned_context: true,
        },
    )
    .unwrap();
    assert_eq!(plan.waves.len(), 2);
    assert_eq!(plan.waves[0].lanes.len(), 2);
    assert_eq!(plan.waves[1].lanes[0].task_id, "root");

    let (run, _, _) = store
        .start_run("ws-bu", plan, "human_director")
        .await
        .unwrap();
    assert_eq!(store.get_task("root").await.unwrap().status, TaskStatus::Blocked);

    // Complete Wave 0 leaves (passing requires_approval = false); gate must still force InReview!
    let mut approval_ids = Vec::new();
    for leaf_id in [&c1.task.id, &c2.task.id] {
        store
            .claim_task_atomic("ws-bu", Some(&run.id), leaf_id, "w-bu", Some(120))
            .await
            .unwrap();
        let handoff = store
            .submit_task_handoff("ws-bu", Some(&run.id), leaf_id, "w-bu", "Leaf done", None, false)
            .await
            .unwrap();
        assert_eq!(handoff.task_status, TaskStatus::InReview);
        approval_ids.push(handoff.approval_id.unwrap());
    }

    // Root must still be blocked until both human confirmations are approved
    assert_eq!(store.get_task("root").await.unwrap().status, TaskStatus::Blocked);
    store
        .resolve_approval(&approval_ids[0], true, "human_director", Some("L1 verified"))
        .await
        .unwrap();
    assert_eq!(store.get_task("root").await.unwrap().status, TaskStatus::Blocked);

    store
        .resolve_approval(&approval_ids[1], true, "human_director", Some("L2 verified"))
        .await
        .unwrap();

    // Now Wave 1 parent unlocks to Ready!
    let run_after = store.get_run(&run.id).await.unwrap();
    assert_eq!(run_after.current_wave, 1);
    assert_eq!(store.get_task("root").await.unwrap().status, TaskStatus::Ready);

    // Complete root
    store
        .claim_task_atomic("ws-bu", Some(&run.id), "root", "w-bu", Some(120))
        .await
        .unwrap();
    let root_handoff = store
        .submit_task_handoff("ws-bu", Some(&run.id), "root", "w-bu", "Rollup complete", None, false)
        .await
        .unwrap();
    assert_eq!(root_handoff.task_status, TaskStatus::Done);
    let done_run = store.advance_run_waves(&run.id).await.unwrap();
    assert_eq!(done_run.status, RunStatus::Completed);
}

#[tokio::test]
async fn replan_run_after_decomposition_replaces_waves_with_new_leaves_at_wave0() {
    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-replan", "/tmp/replan"))
        .await
        .unwrap();
    let root = make_task(
        "root-human",
        "ws-replan",
        TaskStatus::Ready,
        IsolationMode::SharedLock,
        &["src/**"],
    );
    store.create_task(root.clone()).await.unwrap();

    let initial_plan = compile_workflow(
        &[root],
        &[],
        &["root-human".to_string()],
        &CompileOptions {
            entry_task_ids: vec!["root-human".to_string()],
            max_parallel_per_wave: None,
            include_pinned_context: true,
        },
    )
    .unwrap();
    let (run, steps, _) = store
        .start_run("ws-replan", initial_plan, "human_director")
        .await
        .unwrap();
    assert_eq!(steps.len(), 1);

    // Stage 1 decomposes root into 2 leaves
    let c1 = store
        .create_subtask(CreateSubtaskInput {
            workspace_id: "ws-replan".to_string(),
            parent_task_id: "root-human".to_string(),
            title: "Subtask 1".to_string(),
            description: "First leaf".to_string(),
            created_by_type: TaskAuthorType::Agent,
            created_by_id: "planner".to_string(),
            priority: None,
            isolation_mode: Some(IsolationMode::GitWorktree),
            approval_policy: None,
            write_scope: vec!["src/a.rs".to_string()],
            read_scope: Vec::new(),
            preferred_provider: None,
            edge_kind: None,
            metadata: None,
        })
        .await
        .unwrap();
    let c2 = store
        .create_subtask(CreateSubtaskInput {
            workspace_id: "ws-replan".to_string(),
            parent_task_id: "root-human".to_string(),
            title: "Subtask 2".to_string(),
            description: "Second leaf".to_string(),
            created_by_type: TaskAuthorType::Agent,
            created_by_id: "planner".to_string(),
            priority: None,
            isolation_mode: Some(IsolationMode::GitWorktree),
            approval_policy: None,
            write_scope: vec!["src/b.rs".to_string()],
            read_scope: Vec::new(),
            preferred_provider: None,
            edge_kind: None,
            metadata: None,
        })
        .await
        .unwrap();

    let tasks = store.list_tasks("ws-replan", None).await.unwrap();
    let edges = store.list_edges("ws-replan").await.unwrap();
    let expanded_plan = compile_workflow(
        &tasks,
        &edges,
        &["root-human".to_string()],
        &CompileOptions {
            entry_task_ids: vec!["root-human".to_string()],
            max_parallel_per_wave: None,
            include_pinned_context: true,
        },
    )
    .unwrap();

    let (replanned, new_steps, _) = store
        .replan_run_after_decomposition(&run.id, expanded_plan)
        .await
        .unwrap();
    assert_eq!(replanned.compiled_plan.waves.len(), 2);
    assert_eq!(new_steps.len(), 3);
    assert_eq!(store.get_task(&c1.task.id).await.unwrap().status, TaskStatus::Ready);
    assert_eq!(store.get_task(&c2.task.id).await.unwrap().status, TaskStatus::Ready);
    assert_eq!(store.get_task("root-human").await.unwrap().status, TaskStatus::Blocked);
}

#[tokio::test]
async fn delete_edge_clears_parent_task_id_and_delete_task_emits_audit() {
    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-del", "/tmp/del"))
        .await
        .unwrap();

    let parent = make_task(
        "parent-1",
        "ws-del",
        TaskStatus::Ready,
        IsolationMode::SharedLock,
        &[],
    );
    store.create_task(parent).await.unwrap();

    let mut child_ids = Vec::new();
    let mut edge_ids = Vec::new();
    for i in 1..=3 {
        let created = store
            .create_subtask(CreateSubtaskInput {
                workspace_id: "ws-del".to_string(),
                parent_task_id: "parent-1".to_string(),
                title: format!("Child {i}"),
                description: String::new(),
                created_by_type: TaskAuthorType::Human,
                created_by_id: "human_director".to_string(),
                priority: None,
                isolation_mode: None,
                approval_policy: None,
                write_scope: Vec::new(),
                read_scope: Vec::new(),
                preferred_provider: None,
                edge_kind: None,
                metadata: None,
            })
            .await
            .unwrap();
        child_ids.push(created.task.id);
        edge_ids.push(created.edge.id);
    }

    // 4th child is blocked by MAX_CHILDREN_PER_PARENT (3)
    let err4 = store
        .create_subtask(CreateSubtaskInput {
            workspace_id: "ws-del".to_string(),
            parent_task_id: "parent-1".to_string(),
            title: "Child 4".to_string(),
            description: String::new(),
            created_by_type: TaskAuthorType::Human,
            created_by_id: "human_director".to_string(),
            priority: None,
            isolation_mode: None,
            approval_policy: None,
            write_scope: Vec::new(),
            read_scope: Vec::new(),
            preferred_provider: None,
            edge_kind: None,
            metadata: None,
        })
        .await
        .expect_err("4th child must be rejected while 3 children are linked");
    assert!(matches!(err4, LokiroError::PolicyViolation(_)));

    // Deleting edge 0 must detach child 0 (clearing parent_task_id) and free a slot!
    store.delete_edge(&edge_ids[0]).await.unwrap();
    let detached_child = store.get_task(&child_ids[0]).await.unwrap();
    assert_eq!(detached_child.parent_task_id, None);

    // Now creating a replacement 3rd child must succeed
    let replacement = store
        .create_subtask(CreateSubtaskInput {
            workspace_id: "ws-del".to_string(),
            parent_task_id: "parent-1".to_string(),
            title: "Child 4 Replacement".to_string(),
            description: String::new(),
            created_by_type: TaskAuthorType::Human,
            created_by_id: "human_director".to_string(),
            priority: None,
            isolation_mode: None,
            approval_policy: None,
            write_scope: Vec::new(),
            read_scope: Vec::new(),
            preferred_provider: None,
            edge_kind: None,
            metadata: None,
        })
        .await
        .expect("slot must be freed after delete_edge");
    assert_eq!(replacement.remaining_child_slots, 0);

    // Deleting parent must cascade-delete all remaining attached children while preserving detached child 0.
    let outcome = store.delete_task("parent-1").await.unwrap();
    assert_eq!(outcome.workspace_id, "ws-del");
    assert!(outcome.deleted_task_ids.contains(&"parent-1".to_string()));
    assert!(outcome.deleted_task_ids.contains(&child_ids[1]));
    assert!(outcome.deleted_task_ids.contains(&child_ids[2]));
    assert!(outcome.deleted_task_ids.contains(&replacement.task.id));
    assert!(!outcome.deleted_task_ids.contains(&child_ids[0]));

    assert!(matches!(
        store.get_task("parent-1").await,
        Err(LokiroError::NotFound(_))
    ));
    assert!(matches!(
        store.get_task(&child_ids[1]).await,
        Err(LokiroError::NotFound(_))
    ));
    assert!(matches!(
        store.get_task(&child_ids[2]).await,
        Err(LokiroError::NotFound(_))
    ));
    assert!(matches!(
        store.get_task(&replacement.task.id).await,
        Err(LokiroError::NotFound(_))
    ));
    // Detached child 0 must still exist with parent_task_id == None.
    let surviving_detached = store.get_task(&child_ids[0]).await.unwrap();
    assert_eq!(surviving_detached.parent_task_id, None);

    let events = store
        .list_timeline("ws-del", None, Some(0), None, Some(100))
        .await
        .unwrap();
    assert!(events.iter().any(|e| e.event_type == "task.edge_deleted"));
    let root_del = events
        .iter()
        .find(|e| e.event_type == "task.deleted" && e.task_id.as_deref() == Some("parent-1"))
        .expect("root task.deleted event must be emitted");
    assert_eq!(
        root_del.payload["deleted_task_ids"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    assert_eq!(
        root_del.payload["cascaded_child_ids"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    for cid in [&child_ids[1], &child_ids[2], &replacement.task.id] {
        let child_ev = events
            .iter()
            .find(|e| e.event_type == "task.deleted" && e.task_id.as_deref() == Some(cid.as_str()))
            .expect("cascaded child task.deleted event must be emitted");
        assert_eq!(child_ev.payload["cascaded_from_task_id"], "parent-1");
    }
}

#[tokio::test]
async fn record_and_list_llm_usage_populates_defaults_and_broadcasts_audit() {
    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-tel", "/tmp/tel"))
        .await
        .unwrap();
    let task = make_task(
        "t-tel",
        "ws-tel",
        TaskStatus::Ready,
        IsolationMode::SharedLock,
        &["src/**"],
    );
    store.create_task(task).await.unwrap();

    let mut rx = store.subscribe_audit();
    let now = Utc::now();
    let saved = store
        .record_llm_usage(lokiro_core::LlmUsageRecord {
            id: String::new(),
            workspace_id: "ws-tel".to_string(),
            run_id: None,
            task_id: Some("t-tel".to_string()),
            step_id: Some("step-1".to_string()),
            agent_id: Some("agent-1".to_string()),
            provider: AgentProvider::Antigravity,
            transport: AgentTransport::AntigravityConversation,
            model: "gemini-4-neon".to_string(),
            phase: "executing".to_string(),
            input_tokens: 2_000,
            cache_read_tokens: 8_000,
            cache_write_tokens: 0,
            output_tokens: 1_000,
            thinking_tokens: 250,
            context_window: None,
            context_used_tokens: None,
            ttft_ms: Some(420),
            streaming_ms: Some(1_800),
            duration_ms: 2_400,
            tool_calls_count: 3,
            tool_exec_ms: 200,
            cost_usd: None,
            cache_savings_usd: None,
            estimated: false,
            metadata: json!({"source": "test"}),
            created_at: now,
        })
        .await
        .unwrap();

    assert!(!saved.id.is_empty());
    assert_eq!(saved.context_window, Some(1_000_000));
    assert_eq!(saved.context_used_tokens, Some(11_000));
    assert!(saved.cost_usd.is_some());
    assert!(saved.cache_savings_usd.unwrap_or(0.0) > 0.0);

    let rows = store
        .list_llm_usage("ws-tel", None, Some("t-tel"), None)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].cache_read_tokens, 8_000);

    let ev = rx.try_recv().expect("audit event broadcasted");
    assert_eq!(ev.event_type, "telemetry.usage_recorded");
    assert_eq!(ev.task_id.as_deref(), Some("t-tel"));
}

#[tokio::test]
async fn create_subtask_inherits_parent_context_and_preserves_explicit_metadata() {
    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-inh", "/tmp/inh"))
        .await
        .unwrap();

    let mut parent = make_task(
        "parent-inh",
        "ws-inh",
        TaskStatus::Ready,
        IsolationMode::SharedLock,
        &["crates/auth/**"],
    );
    parent.title = "Authentication System".to_string();
    parent.description = "Implement JWT and session refresh".to_string();
    parent.read_scope = vec!["docs/auth-spec.md".to_string()];
    parent.metadata = json!({
        "model": "pro",
        "effort": "high",
        "connector_profile_id": "prof-auth",
        "runtime_hint": "codex",
        "shared_conversation": true,
        "shared_conversation_id": "conv-parent-auth",
        "decomposition_summary": "Split into token issuer and middleware verifier"
    });
    store.create_task(parent).await.unwrap();

    // Child A leaves scope/metadata empty -> inherits scopes and parent context fields
    let child_a = store
        .create_subtask(CreateSubtaskInput {
            workspace_id: "ws-inh".to_string(),
            parent_task_id: "parent-inh".to_string(),
            title: "Token Issuer".to_string(),
            description: "Sign and rotate tokens".to_string(),
            created_by_type: TaskAuthorType::Agent,
            created_by_id: "planner-1".to_string(),
            priority: None,
            isolation_mode: None,
            approval_policy: Some(ApprovalPolicy::OnComplete),
            write_scope: vec![],
            read_scope: vec![],
            preferred_provider: None,
            edge_kind: None,
            metadata: Some(json!({ "role_tag": "worker" })),
        })
        .await
        .unwrap()
        .task;

    assert_eq!(child_a.write_scope, vec!["crates/auth/**".to_string()]);
    assert_eq!(child_a.read_scope, vec!["docs/auth-spec.md".to_string()]);
    assert_eq!(child_a.metadata["role_tag"], "worker");
    assert_eq!(child_a.metadata["model"], "pro");
    assert_eq!(child_a.metadata["effort"], "high");
    assert_eq!(child_a.metadata["connector_profile_id"], "prof-auth");
    assert_eq!(child_a.metadata["runtime_hint"], "codex");
    assert_eq!(child_a.metadata["shared_conversation"], true);
    assert_eq!(child_a.metadata["shared_conversation_id"], "conv-parent-auth");
    assert_eq!(child_a.metadata["parent_conversation_id"], "conv-parent-auth");
    assert_eq!(
        child_a.metadata["decomposition_summary"],
        "Split into token issuer and middleware verifier"
    );
    assert_eq!(child_a.metadata["inherited_parent_title"], "Authentication System");
    assert_eq!(
        child_a.metadata["inherited_parent_description"],
        "Implement JWT and session refresh"
    );
    assert_eq!(child_a.metadata["shared_context_group"], "parent-inh");

    // Child B overrides write_scope, model, and shared_conversation explicitly
    let child_b = store
        .create_subtask(CreateSubtaskInput {
            workspace_id: "ws-inh".to_string(),
            parent_task_id: "parent-inh".to_string(),
            title: "Middleware Verifier".to_string(),
            description: "Validate incoming bearer tokens".to_string(),
            created_by_type: TaskAuthorType::Agent,
            created_by_id: "planner-1".to_string(),
            priority: None,
            isolation_mode: None,
            approval_policy: Some(ApprovalPolicy::OnComplete),
            write_scope: vec!["crates/auth/middleware.rs".to_string()],
            read_scope: vec![],
            preferred_provider: None,
            edge_kind: None,
            metadata: Some(json!({
                "model": "flash",
                "shared_conversation": false
            })),
        })
        .await
        .unwrap()
        .task;

    assert_eq!(
        child_b.write_scope,
        vec!["crates/auth/middleware.rs".to_string()]
    );
    assert_eq!(child_b.metadata["model"], "flash");
    assert_eq!(child_b.metadata["shared_conversation"], false);
    assert_eq!(child_b.metadata["shared_conversation_id"], "conv-parent-auth");
    assert_eq!(
        child_b.metadata["decomposition_summary"],
        "Split into token issuer and middleware verifier"
    );
}

#[tokio::test]
async fn replan_run_preserving_progress_keeps_active_steps_and_blocks_decomposing_ancestors() {
    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-replan-prog", "/tmp/replan-prog"))
        .await
        .unwrap();
    store
        .register_agent(make_agent("w-replan", "ws-replan-prog"))
        .await
        .unwrap();

    for (id, scope) in [
        ("root", "crates/root/**"),
        ("b1", "crates/b1/**"),
        ("b2", "crates/b2/**"),
    ] {
        store
            .create_task(make_task(
                id,
                "ws-replan-prog",
                TaskStatus::Ready,
                IsolationMode::SharedLock,
                &[scope],
            ))
            .await
            .unwrap();
    }
    let now = Utc::now();
    for (i, down) in ["b1", "b2"].iter().enumerate() {
        store
            .create_edge(TaskEdge {
                id: format!("e-top-{i}"),
                workspace_id: "ws-replan-prog".to_string(),
                from_task_id: "root".to_string(),
                to_task_id: (*down).to_string(),
                kind: EdgeKind::HardDependency,
                condition: None,
                created_at: now,
            })
            .await
            .unwrap();
    }

    // Decompose b1 first into l1_done, l1_review, l1_claimed; b2 is still decomposing initially
    let mut b1_leaf_ids = Vec::new();
    for (sub_title, scope, approval) in [
        ("l1_done", "crates/b1/done/**", ApprovalPolicy::None),
        ("l1_review", "crates/b1/review/**", ApprovalPolicy::OnComplete),
        ("l1_claimed", "crates/b1/claimed/**", ApprovalPolicy::None),
    ] {
        let created = store
            .create_subtask(CreateSubtaskInput {
                workspace_id: "ws-replan-prog".to_string(),
                parent_task_id: "b1".to_string(),
                title: sub_title.to_string(),
                description: format!("Leaf {sub_title}"),
                created_by_type: TaskAuthorType::Agent,
                created_by_id: "planner-1".to_string(),
                priority: None,
                isolation_mode: Some(IsolationMode::SharedLock),
                approval_policy: Some(approval),
                write_scope: vec![scope.to_string()],
                read_scope: vec![],
                preferred_provider: None,
                edge_kind: None,
                metadata: None,
            })
            .await
            .unwrap();
        b1_leaf_ids.push(created.task.id);
    }
    let (l1_done_id, l1_review_id, l1_claimed_id) = (
        b1_leaf_ids[0].clone(),
        b1_leaf_ids[1].clone(),
        b1_leaf_ids[2].clone(),
    );

    let tasks_1 = store.list_tasks("ws-replan-prog", None).await.unwrap();
    let edges_1 = store.list_edges("ws-replan-prog").await.unwrap();
    let plan_1 = compile_workflow(
        &tasks_1,
        &edges_1,
        &["root".to_string()],
        &CompileOptions {
            entry_task_ids: vec!["root".to_string()],
            max_parallel_per_wave: None,
            include_pinned_context: true,
        },
    )
    .unwrap();
    let (run, _, _) = store
        .start_run("ws-replan-prog", plan_1, "human_director")
        .await
        .unwrap();

    // Advance l1_done -> Done, l1_review -> InReview, l1_claimed -> Claimed
    store
        .claim_task_atomic("ws-replan-prog", Some(&run.id), &l1_done_id, "w-replan", Some(120))
        .await
        .unwrap();
    let done_handoff = store
        .submit_task_handoff(
            "ws-replan-prog",
            Some(&run.id),
            &l1_done_id,
            "w-replan",
            "Done leaf",
            None,
            false,
        )
        .await
        .unwrap();
    if let Some(aid) = done_handoff.approval_id {
        store
            .resolve_approval(&aid, true, "human_director", Some("Leaf verified"))
            .await
            .unwrap();
    }

    store
        .claim_task_atomic(
            "ws-replan-prog",
            Some(&run.id),
            &l1_review_id,
            "w-replan",
            Some(120),
        )
        .await
        .unwrap();
    store
        .submit_task_handoff(
            "ws-replan-prog",
            Some(&run.id),
            &l1_review_id,
            "w-replan",
            "Review leaf",
            None,
            true,
        )
        .await
        .unwrap();

    store
        .claim_task_atomic(
            "ws-replan-prog",
            Some(&run.id),
            &l1_claimed_id,
            "w-replan",
            Some(120),
        )
        .await
        .unwrap();

    // Add a new leaf under b1? No, simulate b2 producing leaf l2a while another branch b3 is still decomposing.
    store
        .create_task(make_task(
            "b3",
            "ws-replan-prog",
            TaskStatus::Ready,
            IsolationMode::SharedLock,
            &["crates/b3/**"],
        ))
        .await
        .unwrap();
    store
        .create_edge(TaskEdge {
            id: "e-top-b3".to_string(),
            workspace_id: "ws-replan-prog".to_string(),
            from_task_id: "root".to_string(),
            to_task_id: "b3".to_string(),
            kind: EdgeKind::HardDependency,
            condition: None,
            created_at: now,
        })
        .await
        .unwrap();
    store
        .create_subtask(CreateSubtaskInput {
            workspace_id: "ws-replan-prog".to_string(),
            parent_task_id: "b2".to_string(),
            title: "l2a".to_string(),
            description: "Leaf under b2".to_string(),
            created_by_type: TaskAuthorType::Agent,
            created_by_id: "planner-2".to_string(),
            priority: None,
            isolation_mode: Some(IsolationMode::SharedLock),
            approval_policy: Some(ApprovalPolicy::None),
            write_scope: vec!["crates/b2/leaf/**".to_string()],
            read_scope: vec![],
            preferred_provider: None,
            edge_kind: None,
            metadata: None,
        })
        .await
        .unwrap();

    let tasks_2 = store.list_tasks("ws-replan-prog", None).await.unwrap();
    let l2a_id = tasks_2
        .iter()
        .find(|t| t.title == "l2a")
        .map(|t| t.id.clone())
        .unwrap();
    let edges_2 = store.list_edges("ws-replan-prog").await.unwrap();
    let plan_2 = compile_workflow(
        &tasks_2,
        &edges_2,
        &["root".to_string()],
        &CompileOptions {
            entry_task_ids: vec!["root".to_string()],
            max_parallel_per_wave: None,
            include_pinned_context: true,
        },
    )
    .unwrap();

    let reset_ids = std::collections::HashSet::from(["b3".to_string()]);
    store
        .replan_run_preserving_progress(&run.id, plan_2, &reset_ids)
        .await
        .unwrap();

    let steps_after = store.list_run_steps(&run.id).await.unwrap();
    let status_of = |tid: &str| {
        steps_after
            .iter()
            .find(|s| s.task_id == tid)
            .map(|s| s.status)
            .unwrap()
    };
    assert_eq!(status_of(&l1_done_id), TaskStatus::Done);
    assert_eq!(status_of(&l1_review_id), TaskStatus::InReview);
    assert_eq!(status_of(&l1_claimed_id), TaskStatus::Running);
    assert_eq!(status_of(&l2a_id), TaskStatus::Ready);
    assert_eq!(status_of("b3"), TaskStatus::Blocked);
    assert_eq!(status_of("root"), TaskStatus::Blocked);
}

#[tokio::test]
async fn approval_ai_summary_and_continue_with_supplement_lifecycle() {
    use lokiro_core::{ApprovalKind, ApprovalStatus};

    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-sup", "/tmp/sup"))
        .await
        .unwrap();
    store
        .register_agent(make_agent("agent-1", "ws-sup"))
        .await
        .unwrap();
    let leaf = make_task(
        "leaf-sup",
        "ws-sup",
        TaskStatus::Ready,
        IsolationMode::GitWorktree,
        &["src/**"],
    );
    store.create_task(leaf).await.unwrap();

    let plan = compile_workflow(
        &[store.get_task("leaf-sup").await.unwrap()],
        &[],
        &["leaf-sup".to_string()],
        &CompileOptions {
            entry_task_ids: vec!["leaf-sup".to_string()],
            max_parallel_per_wave: None,
            include_pinned_context: true,
        },
    )
    .unwrap();
    let (run, _, _) = store
        .start_run("ws-sup", plan, "human_director")
        .await
        .unwrap();

    store
        .claim_task_atomic("ws-sup", Some(&run.id), "leaf-sup", "agent-1", Some(60))
        .await
        .unwrap();
    let handoff = store
        .submit_task_handoff(
            "ws-sup",
            Some(&run.id),
            "leaf-sup",
            "agent-1",
            "Implemented v1 module; tests passed",
            Some("src/lib.rs (+20)"),
            true,
        )
        .await
        .unwrap();
    let app_id = handoff.approval_id.expect("approval created");

    // 1. Store AI summary
    let summarized = store
        .update_approval_ai_summary(
            &app_id,
            serde_json::json!({
                "conclusion": "Implemented v1 module and passed unit tests.",
                "recommendation": "approve",
                "provider": "antigravity",
                "model": "flash"
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        summarized.payload["ai_summary"]["conclusion"],
        "Implemented v1 module and passed unit tests."
    );

    // 2. Continue approval with supplemental instructions -> resets task & step to Ready
    let continued = store
        .continue_approval_with_supplement(&app_id, "human_director", "Please also add edge-case tests")
        .await
        .unwrap();
    assert_eq!(continued.status, ApprovalStatus::Rejected);
    assert_eq!(
        continued.payload["resolution_action"],
        "continue_with_supplement"
    );
    assert_eq!(
        continued.payload["supplement"],
        "Please also add edge-case tests"
    );

    let updated_task = store.get_task("leaf-sup").await.unwrap();
    assert_eq!(updated_task.status, TaskStatus::Ready);
    assert_eq!(
        updated_task.metadata["latest_human_supplement"],
        "Please also add edge-case tests"
    );
    assert_eq!(
        updated_task.metadata["human_supplements"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let step = store
        .list_run_steps(&run.id)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.task_id == "leaf-sup")
        .unwrap();
    assert_eq!(step.status, TaskStatus::Ready);

    // 3. Also verify duplicate pending approval expiration helper semantics
    let dup = lokiro_core::ApprovalRequest {
        id: "dup-app".to_string(),
        workspace_id: "ws-sup".to_string(),
        run_id: Some(run.id.clone()),
        task_id: Some("leaf-sup".to_string()),
        agent_id: Some("agent-1".to_string()),
        kind: ApprovalKind::TaskCompletion,
        title: "Dup".to_string(),
        description: String::new(),
        payload: serde_json::json!({}),
        status: ApprovalStatus::Pending,
        decided_by: None,
        decision_note: None,
        created_at: Utc::now(),
        decided_at: None,
    };
    store.create_approval(dup).await.unwrap();
    let app2 = lokiro_core::ApprovalRequest {
        id: "main-app-2".to_string(),
        workspace_id: "ws-sup".to_string(),
        run_id: Some(run.id.clone()),
        task_id: Some("leaf-sup".to_string()),
        agent_id: Some("agent-1".to_string()),
        kind: ApprovalKind::TaskCompletion,
        title: "Main 2".to_string(),
        description: String::new(),
        payload: serde_json::json!({}),
        status: ApprovalStatus::Pending,
        decided_by: None,
        decision_note: None,
        created_at: Utc::now(),
        decided_at: None,
    };
    store.create_approval(app2).await.unwrap();
    store
        .continue_approval_with_supplement("main-app-2", "human_director", "Second pass")
        .await
        .unwrap();
    assert_eq!(
        store.get_approval("dup-app").await.unwrap().status,
        ApprovalStatus::Expired
    );
}

#[tokio::test]
async fn manual_task_update_syncs_kanban_run_step_leases_agents_approvals_and_waves() {
    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-sync", "/tmp/ws-sync"))
        .await
        .unwrap();
    store
        .register_agent(make_agent("agent-sync", "ws-sync"))
        .await
        .unwrap();

    let mut parent = make_task(
        "p-sync",
        "ws-sync",
        TaskStatus::Ready,
        IsolationMode::SharedLock,
        &["src/parent.rs"],
    );
    parent.approval_policy = ApprovalPolicy::None;
    let mut child = make_task(
        "c-sync",
        "ws-sync",
        TaskStatus::Ready,
        IsolationMode::SharedLock,
        &["src/child.rs"],
    );
    child.parent_task_id = Some("p-sync".to_string());
    child.approval_policy = ApprovalPolicy::OnComplete;

    store.create_task(parent).await.unwrap();
    store.create_task(child).await.unwrap();
    store
        .create_edge(TaskEdge {
            id: "edge-sync".to_string(),
            workspace_id: "ws-sync".to_string(),
            from_task_id: "p-sync".to_string(),
            to_task_id: "c-sync".to_string(),
            kind: EdgeKind::HardDependency,
            condition: None,
            created_at: Utc::now(),
        })
        .await
        .unwrap();

    let tasks = store.list_tasks("ws-sync", None).await.unwrap();
    let edges = store.list_edges("ws-sync").await.unwrap();
    let plan = compile_workflow(
        &tasks,
        &edges,
        &["p-sync".to_string()],
        &CompileOptions {
            entry_task_ids: vec!["p-sync".to_string()],
            max_parallel_per_wave: None,
            include_pinned_context: true,
        },
    )
    .unwrap();
    let (run, _, _) = store
        .start_run("ws-sync", plan, "human_director")
        .await
        .unwrap();

    // Parent in Wave 1 should have kanban_column synced to "blocked"
    let p_start = store.get_task("p-sync").await.unwrap();
    assert_eq!(p_start.status, TaskStatus::Blocked);
    assert_eq!(p_start.kanban_column, "blocked");

    // Claim child without passing explicit run_id -> active run is auto-resolved
    store
        .claim_task_atomic("ws-sync", None, "c-sync", "agent-sync", Some(120))
        .await
        .unwrap();
    let c_claimed = store.get_task("c-sync").await.unwrap();
    assert_eq!(c_claimed.status, TaskStatus::Claimed);
    assert_eq!(c_claimed.kanban_column, "claimed");
    assert_eq!(store.list_active_leases("ws-sync").await.unwrap().len(), 1);

    // Report progress without explicit run_id -> transitions task & kanban_column to running
    store
        .report_task_progress("ws-sync", None, "c-sync", "agent-sync", Some(30), "Working")
        .await
        .unwrap();
    let c_running = store.get_task("c-sync").await.unwrap();
    assert_eq!(c_running.status, TaskStatus::Running);
    assert_eq!(c_running.kanban_column, "running");
    assert!(c_running.version > c_claimed.version);

    // Handoff into InReview creates pending approval and moves run into WaitingApproval
    let handoff = store
        .submit_task_handoff(
            "ws-sync",
            None,
            "c-sync",
            "agent-sync",
            "Ready for review",
            None,
            true,
        )
        .await
        .unwrap();
    let app_id = handoff.approval_id.expect("expected pending approval");
    assert_eq!(
        store.get_run(&run.id).await.unwrap().status,
        RunStatus::WaitingApproval
    );

    // Manually moving child from InReview -> Ready via update_task expires pending approval,
    // clears assigned_agent_id / run_step.agent_id, and resumes run to Running.
    let c_in_review = store.get_task("c-sync").await.unwrap();
    let c_reset = store
        .update_task(
            "c-sync",
            TaskUpdatePatch {
                status: Some(TaskStatus::Ready),
                expected_version: Some(c_in_review.version),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(c_reset.status, TaskStatus::Ready);
    assert_eq!(c_reset.kanban_column, "ready");
    assert_eq!(c_reset.assigned_agent_id, None);
    assert_eq!(
        store.get_approval(&app_id).await.unwrap().status,
        ApprovalStatus::Expired
    );
    assert_eq!(
        store.get_run(&run.id).await.unwrap().status,
        RunStatus::Running
    );

    // Re-claim child, then manually mark child Done via update_task ->
    // releases leases, frees busy agent, syncs run_step to Done, and unlocks Wave 1 parent!
    store
        .claim_task_atomic("ws-sync", Some(&run.id), "c-sync", "agent-sync", Some(120))
        .await
        .unwrap();
    let c_reclaimed = store.get_task("c-sync").await.unwrap();
    let c_done = store
        .update_task(
            "c-sync",
            TaskUpdatePatch {
                status: Some(TaskStatus::Done),
                expected_version: Some(c_reclaimed.version),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(c_done.status, TaskStatus::Done);
    assert_eq!(c_done.kanban_column, "done");
    assert!(store.list_active_leases("ws-sync").await.unwrap().is_empty());
    let agent_after = store.get_agent("agent-sync").await.unwrap();
    assert_eq!(agent_after.status, AgentStatus::Idle);
    assert_eq!(agent_after.current_task_id, None);

    let run_after = store.get_run(&run.id).await.unwrap();
    assert_eq!(run_after.current_wave, 1);
    assert_eq!(run_after.status, RunStatus::Running);
    let p_unlocked = store.get_task("p-sync").await.unwrap();
    assert_eq!(p_unlocked.status, TaskStatus::Ready);
    assert_eq!(p_unlocked.kanban_column, "ready");
}

#[tokio::test]
async fn run_waiting_approval_and_cancellation_cascade_guards() {
    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-cancel", "/tmp/ws-cancel"))
        .await
        .unwrap();
    store
        .register_agent(make_agent("ag-1", "ws-cancel"))
        .await
        .unwrap();
    store
        .register_agent(make_agent("ag-2", "ws-cancel"))
        .await
        .unwrap();

    let mut leaf1 = make_task(
        "leaf-1",
        "ws-cancel",
        TaskStatus::Ready,
        IsolationMode::GitWorktree,
        &["src/a.rs"],
    );
    leaf1.approval_policy = ApprovalPolicy::OnComplete;
    let mut leaf2 = make_task(
        "leaf-2",
        "ws-cancel",
        TaskStatus::Ready,
        IsolationMode::GitWorktree,
        &["src/b.rs"],
    );
    leaf2.approval_policy = ApprovalPolicy::OnComplete;
    store.create_task(leaf1).await.unwrap();
    store.create_task(leaf2).await.unwrap();

    let tasks = store.list_tasks("ws-cancel", None).await.unwrap();
    let plan = compile_workflow(
        &tasks,
        &[],
        &["leaf-1".to_string(), "leaf-2".to_string()],
        &CompileOptions {
            entry_task_ids: vec!["leaf-1".to_string(), "leaf-2".to_string()],
            max_parallel_per_wave: None,
            include_pinned_context: true,
        },
    )
    .unwrap();
    let (run, _, _) = store
        .start_run("ws-cancel", plan, "human_director")
        .await
        .unwrap();

    // Claim both; handoff leaf-1 into InReview while leaf-2 is still active -> run stays Running
    store
        .claim_task_atomic("ws-cancel", Some(&run.id), "leaf-1", "ag-1", Some(120))
        .await
        .unwrap();
    store
        .claim_task_atomic("ws-cancel", Some(&run.id), "leaf-2", "ag-2", Some(120))
        .await
        .unwrap();
    let h1 = store
        .submit_task_handoff("ws-cancel", Some(&run.id), "leaf-1", "ag-1", "Done 1", None, true)
        .await
        .unwrap();
    assert_eq!(h1.task_status, TaskStatus::InReview);
    assert_eq!(
        store.get_run(&run.id).await.unwrap().status,
        RunStatus::Running
    );

    // Duplicate handoff on InReview task must be rejected with Conflict (no duplicate approval)
    let dup_err = store
        .submit_task_handoff("ws-cancel", Some(&run.id), "leaf-1", "ag-1", "Dup", None, true)
        .await
        .unwrap_err();
    assert!(matches!(dup_err, lokiro_core::LokiroError::Conflict(_)));

    // Calling release_or_fail_task(fail=true) on an already InReview task must NOT overwrite InReview
    store
        .release_or_fail_task("ws-cancel", Some(&run.id), "leaf-1", "ag-1", true, "late error")
        .await
        .unwrap();
    assert_eq!(
        store.get_task("leaf-1").await.unwrap().status,
        TaskStatus::InReview
    );

    // Cancel run while leaf-1 is InReview and leaf-2 is Claimed (with active lease & busy ag-2)
    let cancelled = store
        .update_run_status(&run.id, RunStatus::Cancelled, "human_director")
        .await
        .unwrap();
    assert_eq!(cancelled.status, RunStatus::Cancelled);

    // Pending approval expired, leases released, ag-2 idle, steps cancelled, tasks reset to Ready!
    assert_eq!(
        store
            .get_approval(h1.approval_id.as_deref().unwrap())
            .await
            .unwrap()
            .status,
        ApprovalStatus::Expired
    );
    assert!(store.list_active_leases("ws-cancel").await.unwrap().is_empty());
    assert_eq!(store.get_agent("ag-2").await.unwrap().status, AgentStatus::Idle);
    assert_eq!(store.get_agent("ag-2").await.unwrap().current_task_id, None);
    for step in store.list_run_steps(&run.id).await.unwrap() {
        assert_eq!(step.status, TaskStatus::Cancelled);
    }
    for tid in ["leaf-1", "leaf-2"] {
        let t = store.get_task(tid).await.unwrap();
        assert_eq!(t.status, TaskStatus::Ready);
        assert_eq!(t.kanban_column, "ready");
        assert_eq!(t.assigned_agent_id, None);
    }

    // Cannot resume a cancelled run or submit handoff into a cancelled run
    let resume_err = store
        .update_run_status(&run.id, RunStatus::Running, "human_director")
        .await
        .unwrap_err();
    assert!(matches!(resume_err, lokiro_core::LokiroError::Conflict(_)));

    let late_handoff = store
        .submit_task_handoff("ws-cancel", Some(&run.id), "leaf-2", "ag-2", "Late", None, false)
        .await
        .unwrap_err();
    assert!(matches!(late_handoff, lokiro_core::LokiroError::Conflict(_)));
}

#[tokio::test]
async fn cancelled_step_unblocks_wave_and_rejected_approval_clears_assignment() {
    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-edge", "/tmp/ws-edge"))
        .await
        .unwrap();
    store
        .register_agent(make_agent("ag-e", "ws-edge"))
        .await
        .unwrap();

    let mut parent = make_task(
        "p-e",
        "ws-edge",
        TaskStatus::Ready,
        IsolationMode::SharedLock,
        &["src/p.rs"],
    );
    parent.approval_policy = ApprovalPolicy::OnComplete;
    let mut c1 = make_task(
        "c1-e",
        "ws-edge",
        TaskStatus::Ready,
        IsolationMode::SharedLock,
        &["src/c1.rs"],
    );
    c1.parent_task_id = Some("p-e".to_string());
    c1.approval_policy = ApprovalPolicy::None;
    let mut c2 = make_task(
        "c2-e",
        "ws-edge",
        TaskStatus::Ready,
        IsolationMode::SharedLock,
        &["src/c2.rs"],
    );
    c2.parent_task_id = Some("p-e".to_string());
    c2.approval_policy = ApprovalPolicy::None;

    store.create_task(parent).await.unwrap();
    store.create_task(c1).await.unwrap();
    store.create_task(c2).await.unwrap();
    for cid in ["c1-e", "c2-e"] {
        store
            .create_edge(TaskEdge {
                id: format!("e-{cid}"),
                workspace_id: "ws-edge".to_string(),
                from_task_id: "p-e".to_string(),
                to_task_id: cid.to_string(),
                kind: EdgeKind::HardDependency,
                condition: None,
                created_at: Utc::now(),
            })
            .await
            .unwrap();
    }

    let tasks = store.list_tasks("ws-edge", None).await.unwrap();
    let edges = store.list_edges("ws-edge").await.unwrap();
    let plan = compile_workflow(
        &tasks,
        &edges,
        &["p-e".to_string()],
        &CompileOptions {
            entry_task_ids: vec!["p-e".to_string()],
            max_parallel_per_wave: None,
            include_pinned_context: true,
        },
    )
    .unwrap();
    let (run, _, _) = store
        .start_run("ws-edge", plan, "human_director")
        .await
        .unwrap();

    // Handoff c1-e (bottom-up leaf -> InReview with human confirmation), cancel c2-e manually ->
    // Wave 0 has [InReview, Cancelled] so run enters WaitingApproval; approving c1-e then unlocks Wave 1!
    store
        .claim_task_atomic("ws-edge", Some(&run.id), "c1-e", "ag-e", Some(60))
        .await
        .unwrap();
    let h_c1 = store
        .submit_task_handoff("ws-edge", Some(&run.id), "c1-e", "ag-e", "c1 done", None, false)
        .await
        .unwrap();
    assert_eq!(h_c1.task_status, TaskStatus::InReview);
    let c1_app_id = h_c1.approval_id.expect("leaf c1-e requires human confirm");

    let c2_cur = store.get_task("c2-e").await.unwrap();
    store
        .update_task(
            "c2-e",
            TaskUpdatePatch {
                status: Some(TaskStatus::Cancelled),
                expected_version: Some(c2_cur.version),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        store.get_run(&run.id).await.unwrap().status,
        RunStatus::WaitingApproval
    );

    store
        .resolve_approval(&c1_app_id, true, "human_director", Some("LGTM"))
        .await
        .unwrap();

    let run_w1 = store.get_run(&run.id).await.unwrap();
    assert_eq!(run_w1.current_wave, 1);
    assert_eq!(run_w1.status, RunStatus::Running);
    assert_eq!(store.get_task("p-e").await.unwrap().status, TaskStatus::Ready);

    // Cancelled prerequisite c2-e must NOT block claiming unlocked Wave 1 parent p-e!
    store
        .claim_task_atomic("ws-edge", Some(&run.id), "p-e", "ag-e", Some(60))
        .await
        .unwrap();
    let hp = store
        .submit_task_handoff("ws-edge", Some(&run.id), "p-e", "ag-e", "p review", None, true)
        .await
        .unwrap();
    let app_id = hp.approval_id.expect("approval for p-e");
    assert_eq!(
        store.get_run(&run.id).await.unwrap().status,
        RunStatus::WaitingApproval
    );

    // Reject approval -> task & step become Blocked, assignment cleared, run pauses out of WaitingApproval
    store
        .resolve_approval(&app_id, false, "human_director", Some("Needs rework"))
        .await
        .unwrap();
    let p_rejected = store.get_task("p-e").await.unwrap();
    assert_eq!(p_rejected.status, TaskStatus::Blocked);
    assert_eq!(p_rejected.kanban_column, "blocked");
    assert_eq!(p_rejected.assigned_agent_id, None);
    let p_step = store
        .list_run_steps(&run.id)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.task_id == "p-e")
        .unwrap();
    assert_eq!(p_step.status, TaskStatus::Blocked);
    assert_eq!(p_step.agent_id, None);
    assert_eq!(
        store.get_run(&run.id).await.unwrap().status,
        RunStatus::Running
    );
}

#[tokio::test]
async fn orchestrator_durability_tables_and_cancel_recovery_work() {
    use lokiro_core::{ApprovalKind, ApprovalRequest};
    use lokiro_store::{
        PendingWorktreeMergeRecord, RunDispatchMode, RunRuntimeState, RuntimeJob, RuntimeJobKind,
        RuntimeJobStatus, SharedSessionRecord,
    };

    let store = Store::in_memory().await.unwrap();
    let table_names: Vec<String> = sqlx::query(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE '_sqlx%' ORDER BY name",
    )
    .fetch_all(store.pool())
    .await
    .unwrap()
    .into_iter()
    .map(|r| r.get("name"))
    .collect();

    for expected in [
        "run_runtime_state",
        "runtime_jobs",
        "pending_worktree_merges",
        "shared_sessions",
    ] {
        assert!(
            table_names.contains(&expected.to_string()),
            "missing durable table {expected}"
        );
    }

    store
        .create_workspace(make_workspace("ws-dur", "/tmp/dur"))
        .await
        .unwrap();
    store
        .register_agent(make_agent("ag-dur", "ws-dur"))
        .await
        .unwrap();
    let t_ready = store
        .create_task(make_task(
            "t-dur-1",
            "ws-dur",
            TaskStatus::Ready,
            IsolationMode::SharedLock,
            &["src/a.rs"],
        ))
        .await
        .unwrap();
    let t_blocked = store
        .create_task(make_task(
            "t-dur-blocked",
            "ws-dur",
            TaskStatus::Blocked,
            IsolationMode::SharedLock,
            &["src/b.rs"],
        ))
        .await
        .unwrap();

    let plan = compile_workflow(
        &[t_ready.clone(), t_blocked.clone()],
        &[],
        &[t_ready.id.clone(), t_blocked.id.clone()],
        &CompileOptions {
            entry_task_ids: vec![t_ready.id.clone(), t_blocked.id.clone()],
            max_parallel_per_wave: None,
            include_pinned_context: true,
        },
    )
    .unwrap();
    let (run, _, _) = store
        .start_run("ws-dur", plan.clone(), "human_director")
        .await
        .unwrap();
    let blocked_set = std::collections::HashSet::from([t_blocked.id.clone()]);
    store
        .replan_run_preserving_progress(&run.id, plan, &blocked_set)
        .await
        .unwrap();

    // 1. RunRuntimeState CRUD + list_active_runs_all_workspaces
    let now = Utc::now();
    store
        .upsert_run_runtime_state(RunRuntimeState {
            run_id: run.id.clone(),
            workspace_id: "ws-dur".to_string(),
            dispatch_mode: RunDispatchMode::Live,
            decomposing: true,
            override_provider: Some(AgentProvider::Antigravity),
            override_model: Some("gemini-3.5-pro".to_string()),
            override_effort: Some(ReasoningEffort::High),
            recovery_attempts: 0,
            last_error: None,
            updated_at: now,
        })
        .await
        .unwrap();
    let rt = store.get_run_runtime_state(&run.id).await.unwrap().unwrap();
    assert_eq!(rt.dispatch_mode, RunDispatchMode::Live);
    assert!(rt.decomposing);
    store.set_run_decomposing(&run.id, false).await.unwrap();
    store
        .increment_run_recovery_attempts(&run.id, Some("transient"))
        .await
        .unwrap();
    let rt2 = store.get_run_runtime_state(&run.id).await.unwrap().unwrap();
    assert!(!rt2.decomposing);
    assert_eq!(rt2.recovery_attempts, 1);
    assert_eq!(rt2.last_error.as_deref(), Some("transient"));
    assert_eq!(
        store
            .list_active_runs_all_workspaces()
            .await
            .unwrap()
            .into_iter()
            .filter(|r| r.id == run.id)
            .count(),
        1
    );

    // 2. RuntimeJob CRUD
    let job_dec = store
        .create_runtime_job(RuntimeJob {
            id: "job-dec-dur".to_string(),
            workspace_id: "ws-dur".to_string(),
            run_id: Some(run.id.clone()),
            task_id: t_blocked.id.clone(),
            job_kind: RuntimeJobKind::Decompose,
            status: RuntimeJobStatus::Running,
            provider: Some(AgentProvider::Antigravity),
            transport: Some(AgentTransport::AntigravityConversation),
            agent_id: Some("ag-dur".to_string()),
            conversation_id: None,
            model: None,
            effort: None,
            attempt_count: 1,
            last_error: None,
            payload_json: json!({ "target_count": 2 }),
            started_at: now,
            updated_at: now,
            finished_at: None,
        })
        .await
        .unwrap();
    store
        .update_runtime_job_conversation(&job_dec.id, "conv-123", Some("gemini-3.5-pro"))
        .await
        .unwrap();
    assert!(
        store
            .has_active_runtime_job_for_task(&t_blocked.id, RuntimeJobKind::Decompose)
            .await
            .unwrap()
    );
    assert!(
        store
            .get_active_decomposing_task_ids(&run.id)
            .await
            .unwrap()
            .contains(&t_blocked.id)
    );
    assert_eq!(
        store
            .count_runtime_jobs_for_task(Some(&run.id), &t_blocked.id, RuntimeJobKind::Decompose)
            .await
            .unwrap(),
        1
    );
    store
        .finish_runtime_job(&job_dec.id, RuntimeJobStatus::Completed, None)
        .await
        .unwrap();
    assert!(
        !store
            .has_active_runtime_job_for_task(&t_blocked.id, RuntimeJobKind::Decompose)
            .await
            .unwrap()
    );

    // 3. PendingWorktreeMerge & SharedSession CRUD
    store
        .upsert_pending_worktree_merge(PendingWorktreeMergeRecord {
            run_id: run.id.clone(),
            task_id: t_ready.id.clone(),
            repo_root: "/tmp/dur".to_string(),
            worktree_path: "/tmp/dur-wt".to_string(),
            branch: "task/dur".to_string(),
            target_branch: "main".to_string(),
            created_at: now,
        })
        .await
        .unwrap();
    assert!(
        store
            .take_pending_worktree_merge(&run.id, &t_ready.id)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .take_pending_worktree_merge(&run.id, &t_ready.id)
            .await
            .unwrap()
            .is_none()
    );
    store
        .upsert_pending_worktree_merge(PendingWorktreeMergeRecord {
            run_id: run.id.clone(),
            task_id: t_blocked.id.clone(),
            repo_root: "/tmp/dur".to_string(),
            worktree_path: "/tmp/dur-wt2".to_string(),
            branch: "task/dur2".to_string(),
            target_branch: "main".to_string(),
            created_at: now,
        })
        .await
        .unwrap();
    assert_eq!(
        store
            .take_all_pending_worktree_merges_for_run(&run.id)
            .await
            .unwrap()
            .len(),
        1
    );

    store
        .upsert_shared_session(SharedSessionRecord {
            scope_key: run.id.clone(),
            parent_task_id: t_blocked.id.clone(),
            conversation_id: "conv-shared-1".to_string(),
            provider: AgentProvider::Antigravity,
            transport: AgentTransport::AntigravityConversation,
            model: Some("gemini-3.5-flash".to_string()),
            turns_json: json!([{ "role": "user", "text": "hello" }]),
            updated_at: now,
        })
        .await
        .unwrap();
    assert!(
        store
            .has_shared_session(&run.id, &t_blocked.id)
            .await
            .unwrap()
    );
    assert_eq!(
        store
            .get_shared_session(&run.id, &t_blocked.id)
            .await
            .unwrap()
            .unwrap()
            .conversation_id,
        "conv-shared-1"
    );

    // 4. reset_interrupted_step_to_ready & expire_orphaned_command_approvals
    store
        .claim_task_atomic("ws-dur", Some(&run.id), &t_ready.id, "ag-dur", Some(120))
        .await
        .unwrap();
    assert!(
        store
            .reset_interrupted_step_to_ready("ws-dur", &run.id, &t_ready.id, "server restarted")
            .await
            .unwrap()
    );
    assert_eq!(
        store.get_task(&t_ready.id).await.unwrap().status,
        TaskStatus::Ready
    );
    let cmd_app = store
        .create_approval(ApprovalRequest {
            id: "app-cmd-1".to_string(),
            workspace_id: "ws-dur".to_string(),
            run_id: Some(run.id.clone()),
            task_id: Some(t_ready.id.clone()),
            agent_id: Some("ag-dur".to_string()),
            kind: ApprovalKind::CommandExecution,
            title: "Run cargo test".to_string(),
            description: String::new(),
            payload: json!({}),
            status: ApprovalStatus::Pending,
            decided_by: None,
            decision_note: None,
            created_at: now,
            decided_at: None,
        })
        .await
        .unwrap();
    let complete_app = store
        .create_approval(ApprovalRequest {
            id: "app-done-1".to_string(),
            workspace_id: "ws-dur".to_string(),
            run_id: Some(run.id.clone()),
            task_id: Some(t_ready.id.clone()),
            agent_id: Some("ag-dur".to_string()),
            kind: ApprovalKind::TaskCompletion,
            title: "Verify complete".to_string(),
            description: String::new(),
            payload: json!({}),
            status: ApprovalStatus::Pending,
            decided_by: None,
            decision_note: None,
            created_at: now,
            decided_at: None,
        })
        .await
        .unwrap();
    let expired = store
        .expire_orphaned_command_approvals(&run.id, "restarted")
        .await
        .unwrap();
    assert_eq!(expired, 1);
    assert_eq!(
        store.get_approval(&cmd_app.id).await.unwrap().status,
        ApprovalStatus::Expired
    );
    assert_eq!(
        store.get_approval(&complete_app.id).await.unwrap().status,
        ApprovalStatus::Pending
    );

    // 5. Cancelling run releases blocked tasks back to ready and cancels active runtime_jobs
    store.set_run_decomposing(&run.id, true).await.unwrap();
    store
        .create_runtime_job(RuntimeJob {
            id: "job-cancel-1".to_string(),
            workspace_id: "ws-dur".to_string(),
            run_id: Some(run.id.clone()),
            task_id: t_ready.id.clone(),
            job_kind: RuntimeJobKind::Step,
            status: RuntimeJobStatus::Running,
            provider: Some(AgentProvider::Claude),
            transport: Some(AgentTransport::McpStreamableHttp),
            agent_id: Some("ag-dur".to_string()),
            conversation_id: None,
            model: None,
            effort: None,
            attempt_count: 1,
            last_error: None,
            payload_json: json!({}),
            started_at: now,
            updated_at: now,
            finished_at: None,
        })
        .await
        .unwrap();
    store
        .update_run_status(&run.id, RunStatus::Cancelled, "human_director")
        .await
        .unwrap();
    assert_eq!(
        store.get_task(&t_blocked.id).await.unwrap().status,
        TaskStatus::Ready
    );
    assert!(
        store
            .list_active_runtime_jobs(Some(&run.id))
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        !store
            .get_run_runtime_state(&run.id)
            .await
            .unwrap()
            .unwrap()
            .decomposing
    );
}

#[tokio::test]
async fn multi_task_waiting_approval_unblocks_and_failed_run_cleans_up_siblings_and_guards() {
    use lokiro_store::{
        RunDispatchMode, RunRuntimeState, RuntimeJob, RuntimeJobKind, RuntimeJobStatus,
    };

    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-multi-wa", "/tmp/multi-wa"))
        .await
        .unwrap();
    store
        .register_agent(make_agent("ag-a", "ws-multi-wa"))
        .await
        .unwrap();
    store
        .register_agent(make_agent("ag-b", "ws-multi-wa"))
        .await
        .unwrap();

    let mut t1 = make_task(
        "t1",
        "ws-multi-wa",
        TaskStatus::Ready,
        IsolationMode::SharedLock,
        &["src/t1.rs"],
    );
    t1.approval_policy = ApprovalPolicy::OnComplete;
    let mut t2 = make_task(
        "t2",
        "ws-multi-wa",
        TaskStatus::Ready,
        IsolationMode::SharedLock,
        &["src/t2.rs"],
    );
    t2.approval_policy = ApprovalPolicy::OnComplete;
    store.create_task(t1).await.unwrap();
    store.create_task(t2).await.unwrap();

    let tasks = store.list_tasks("ws-multi-wa", None).await.unwrap();
    let plan = compile_workflow(
        &tasks,
        &[],
        &["t1".to_string(), "t2".to_string()],
        &CompileOptions {
            entry_task_ids: vec!["t1".to_string(), "t2".to_string()],
            max_parallel_per_wave: None,
            include_pinned_context: true,
        },
    )
    .unwrap();
    let (run, _, _) = store
        .start_run("ws-multi-wa", plan, "human_director")
        .await
        .unwrap();

    // Claim & handoff both tasks into InReview -> run enters WaitingApproval
    store
        .claim_task_atomic("ws-multi-wa", Some(&run.id), "t1", "ag-a", Some(120))
        .await
        .unwrap();
    store
        .claim_task_atomic("ws-multi-wa", Some(&run.id), "t2", "ag-b", Some(120))
        .await
        .unwrap();

    // Ownership guard: ag-b cannot handoff or release/fail ag-a's claimed task t1
    let hijack_err = store
        .submit_task_handoff("ws-multi-wa", Some(&run.id), "t1", "ag-b", "Hijack", None, false)
        .await
        .unwrap_err();
    assert!(matches!(hijack_err, lokiro_core::LokiroError::Conflict(_)));
    store
        .release_or_fail_task("ws-multi-wa", Some(&run.id), "t1", "ag-b", true, "stale fail")
        .await
        .unwrap();
    assert_eq!(store.get_task("t1").await.unwrap().status, TaskStatus::Claimed);
    assert_eq!(
        store.get_task("t1").await.unwrap().assigned_agent_id.as_deref(),
        Some("ag-a")
    );

    let h1 = store
        .submit_task_handoff("ws-multi-wa", Some(&run.id), "t1", "ag-a", "Done t1", None, true)
        .await
        .unwrap();
    let _h2 = store
        .submit_task_handoff("ws-multi-wa", Some(&run.id), "t2", "ag-b", "Done t2", None, true)
        .await
        .unwrap();
    assert_eq!(
        store.get_run(&run.id).await.unwrap().status,
        RunStatus::WaitingApproval
    );

    // release_or_fail_task(fail=false) on an InReview task must NOT revert it to Ready!
    store
        .release_or_fail_task("ws-multi-wa", Some(&run.id), "t1", "ag-a", false, "late pause release")
        .await
        .unwrap();
    assert_eq!(store.get_task("t1").await.unwrap().status, TaskStatus::InReview);

    // Manually move t1 from InReview -> Ready while t2 is STILL InReview ->
    // run MUST exit WaitingApproval back to Running so t1 can be claimed!
    let t1_cur = store.get_task("t1").await.unwrap();
    store
        .update_task(
            "t1",
            TaskUpdatePatch {
                status: Some(TaskStatus::Ready),
                expected_version: Some(t1_cur.version),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        store.get_run(&run.id).await.unwrap().status,
        RunStatus::Running
    );
    assert_eq!(
        store
            .get_approval(h1.approval_id.as_deref().unwrap())
            .await
            .unwrap()
            .status,
        ApprovalStatus::Expired
    );

    // Re-claim t1 (succeeds because run is Running!), pause run, then handoff t1 without run_id ->
    // paused run's run_step still stays in sync!
    store
        .claim_task_atomic("ws-multi-wa", Some(&run.id), "t1", "ag-a", Some(120))
        .await
        .unwrap();
    store
        .update_run_status(&run.id, RunStatus::Paused, "human_director")
        .await
        .unwrap();
    let h1_paused = store
        .submit_task_handoff("ws-multi-wa", None, "t1", "ag-a", "Done while paused", None, true)
        .await
        .unwrap();
    assert_eq!(h1_paused.task_status, TaskStatus::InReview);
    let step_t1 = store
        .list_run_steps(&run.id)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.task_id == "t1")
        .unwrap();
    assert_eq!(step_t1.status, TaskStatus::InReview);

    // continue_approval_with_supplement while run is Paused MUST keep run Paused!
    store
        .continue_approval_with_supplement(
            h1_paused.approval_id.as_deref().unwrap(),
            "human_director",
            "Add tests",
        )
        .await
        .unwrap();
    assert_eq!(
        store.get_run(&run.id).await.unwrap().status,
        RunStatus::Paused
    );
    assert_eq!(store.get_task("t1").await.unwrap().status, TaskStatus::Ready);

    // Resume run, claim t1, create durable runtime job + decomposing=true, then fail t1 ->
    // failing the run MUST clean up sibling t2 (InReview + pending approval), leases, agents, and runtime_jobs!
    store
        .update_run_status(&run.id, RunStatus::Running, "human_director")
        .await
        .unwrap();
    let now = Utc::now();
    store
        .upsert_run_runtime_state(RunRuntimeState {
            run_id: run.id.clone(),
            workspace_id: "ws-multi-wa".to_string(),
            dispatch_mode: RunDispatchMode::Live,
            decomposing: true,
            override_provider: None,
            override_model: None,
            override_effort: None,
            recovery_attempts: 0,
            last_error: None,
            updated_at: now,
        })
        .await
        .unwrap();
    store
        .create_runtime_job(RuntimeJob {
            id: "job-t1-fail".to_string(),
            workspace_id: "ws-multi-wa".to_string(),
            run_id: Some(run.id.clone()),
            task_id: "t1".to_string(),
            job_kind: RuntimeJobKind::Step,
            status: RuntimeJobStatus::Running,
            provider: Some(AgentProvider::Mock),
            transport: Some(AgentTransport::InProcess),
            agent_id: Some("ag-a".to_string()),
            conversation_id: None,
            model: None,
            effort: None,
            attempt_count: 1,
            last_error: None,
            payload_json: json!({}),
            started_at: now,
            updated_at: now,
            finished_at: None,
        })
        .await
        .unwrap();
    store
        .claim_task_atomic("ws-multi-wa", Some(&run.id), "t1", "ag-a", Some(120))
        .await
        .unwrap();
    store
        .release_or_fail_task("ws-multi-wa", Some(&run.id), "t1", "ag-a", true, "boom")
        .await
        .unwrap();

    assert_eq!(
        store.get_run(&run.id).await.unwrap().status,
        RunStatus::Failed
    );
    // Sibling t2 was InReview with pending approval -> approval expired, step cancelled, task released to Ready!
    assert_eq!(store.get_task("t2").await.unwrap().status, TaskStatus::Ready);
    assert!(
        store
            .list_approvals("ws-multi-wa", Some(ApprovalStatus::Pending))
            .await
            .unwrap()
            .is_empty()
    );
    assert!(store.list_active_leases("ws-multi-wa").await.unwrap().is_empty());
    assert!(
        store
            .list_active_runtime_jobs(Some(&run.id))
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        !store
            .get_run_runtime_state(&run.id)
            .await
            .unwrap()
            .unwrap()
            .decomposing
    );
}

#[tokio::test]
async fn delete_task_frees_agent_expires_approvals_and_advances_active_run() {
    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-del-sync", "/tmp/del-sync"))
        .await
        .unwrap();
    store
        .register_agent(make_agent("ag-del", "ws-del-sync"))
        .await
        .unwrap();

    let mut parent = make_task(
        "p-del",
        "ws-del-sync",
        TaskStatus::Ready,
        IsolationMode::SharedLock,
        &["src/p.rs"],
    );
    parent.approval_policy = ApprovalPolicy::None;
    let mut child = make_task(
        "c-del",
        "ws-del-sync",
        TaskStatus::Ready,
        IsolationMode::SharedLock,
        &["src/c.rs"],
    );
    child.parent_task_id = Some("p-del".to_string());
    child.approval_policy = ApprovalPolicy::OnComplete;
    store.create_task(parent).await.unwrap();
    store.create_task(child).await.unwrap();
    store
        .create_edge(TaskEdge {
            id: "edge-del".to_string(),
            workspace_id: "ws-del-sync".to_string(),
            from_task_id: "p-del".to_string(),
            to_task_id: "c-del".to_string(),
            kind: EdgeKind::HardDependency,
            condition: None,
            created_at: Utc::now(),
        })
        .await
        .unwrap();

    let tasks = store.list_tasks("ws-del-sync", None).await.unwrap();
    let edges = store.list_edges("ws-del-sync").await.unwrap();
    let plan = compile_workflow(
        &tasks,
        &edges,
        &["p-del".to_string()],
        &CompileOptions {
            entry_task_ids: vec!["p-del".to_string()],
            max_parallel_per_wave: None,
            include_pinned_context: true,
        },
    )
    .unwrap();
    let (run, _, _) = store
        .start_run("ws-del-sync", plan, "human_director")
        .await
        .unwrap();

    // Claim child (busy agent + active lease) and create a pending command approval for it
    store
        .claim_task_atomic("ws-del-sync", Some(&run.id), "c-del", "ag-del", Some(120))
        .await
        .unwrap();
    let app = store
        .create_approval(lokiro_core::ApprovalRequest {
            id: "app-del-1".to_string(),
            workspace_id: "ws-del-sync".to_string(),
            run_id: Some(run.id.clone()),
            task_id: Some("c-del".to_string()),
            agent_id: Some("ag-del".to_string()),
            kind: lokiro_core::ApprovalKind::CommandExecution,
            title: "Run command".to_string(),
            description: String::new(),
            payload: json!({}),
            status: ApprovalStatus::Pending,
            decided_by: None,
            decision_note: None,
            created_at: Utc::now(),
            decided_at: None,
        })
        .await
        .unwrap();

    // Delete child while it is running -> agent must become Idle, approval Expired, run advances to Wave 1 & unlocks p-del!
    store.delete_task("c-del").await.unwrap();

    let agent = store.get_agent("ag-del").await.unwrap();
    assert_eq!(agent.status, AgentStatus::Idle);
    assert_eq!(agent.current_task_id, None);
    assert_eq!(
        store.get_approval(&app.id).await.unwrap().status,
        ApprovalStatus::Expired
    );
    assert!(store.list_active_leases("ws-del-sync").await.unwrap().is_empty());

    let run_after = store.get_run(&run.id).await.unwrap();
    assert_eq!(run_after.current_wave, 1);
    assert_eq!(run_after.status, RunStatus::Running);
    assert_eq!(
        store.get_task("p-del").await.unwrap().status,
        TaskStatus::Ready
    );
}

#[tokio::test]
async fn delete_task_emits_task_updated_for_unlocked_standalone_parent() {
    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-del-parent-ev", "/tmp/del-parent-ev"))
        .await
        .unwrap();

    let parent = make_task(
        "p-blocked",
        "ws-del-parent-ev",
        TaskStatus::Blocked,
        IsolationMode::SharedLock,
        &["src/p.rs"],
    );
    let mut child = make_task(
        "c-prereq",
        "ws-del-parent-ev",
        TaskStatus::Ready,
        IsolationMode::SharedLock,
        &["src/c.rs"],
    );
    child.parent_task_id = Some("p-blocked".to_string());
    store.create_task(parent).await.unwrap();
    store.create_task(child).await.unwrap();
    store
        .create_edge(TaskEdge {
            id: "edge-p-c".to_string(),
            workspace_id: "ws-del-parent-ev".to_string(),
            from_task_id: "p-blocked".to_string(),
            to_task_id: "c-prereq".to_string(),
            kind: EdgeKind::HardDependency,
            condition: None,
            created_at: Utc::now(),
        })
        .await
        .unwrap();

    let mut rx = store.subscribe_audit();
    store.delete_task("c-prereq").await.unwrap();

    assert_eq!(
        store.get_task("p-blocked").await.unwrap().status,
        TaskStatus::Ready
    );

    let timeline = store
        .list_timeline("ws-del-parent-ev", None, Some(0), None, Some(50))
        .await
        .unwrap();
    let unlocked_ev = timeline
        .iter()
        .find(|e| e.event_type == "task.updated" && e.task_id.as_deref() == Some("p-blocked"))
        .expect("delete_task must emit task.updated for unlocked standalone parent");
    assert_eq!(unlocked_ev.payload["status"], "ready");
    assert_eq!(unlocked_ev.payload["previous_status"], "blocked");
    assert_eq!(unlocked_ev.payload["deleted_task_id"], "c-prereq");

    // Verify broadcast subscriber also received both task.deleted and task.updated.
    let mut seen_types = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        seen_types.push((ev.event_type, ev.task_id));
    }
    assert!(seen_types.contains(&("task.deleted".to_string(), Some("c-prereq".to_string()))));
    assert!(seen_types.contains(&("task.updated".to_string(), Some("p-blocked".to_string()))));
}

#[tokio::test]
async fn cleanup_terminated_run_expires_null_run_id_task_approvals_but_preserves_context_patch() {
    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-null-app", "/tmp/null-app"))
        .await
        .unwrap();
    store
        .register_agent(make_agent("ag-1", "ws-null-app"))
        .await
        .unwrap();
    store
        .register_agent(make_agent("ag-2", "ws-null-app"))
        .await
        .unwrap();

    let mut t1 = make_task(
        "t1",
        "ws-null-app",
        TaskStatus::Ready,
        IsolationMode::SharedLock,
        &["src/a.rs"],
    );
    t1.approval_policy = ApprovalPolicy::None;
    let mut t2 = make_task(
        "t2",
        "ws-null-app",
        TaskStatus::Ready,
        IsolationMode::SharedLock,
        &["src/b.rs"],
    );
    t2.approval_policy = ApprovalPolicy::OnComplete;
    store.create_task(t1).await.unwrap();
    store.create_task(t2).await.unwrap();

    let tasks = store.list_tasks("ws-null-app", None).await.unwrap();
    let plan = compile_workflow(
        &tasks,
        &[],
        &["t1".to_string(), "t2".to_string()],
        &CompileOptions {
            entry_task_ids: vec!["t1".to_string(), "t2".to_string()],
            max_parallel_per_wave: None,
            include_pinned_context: true,
        },
    )
    .unwrap();
    let (run, _, _) = store
        .start_run("ws-null-app", plan, "human_director")
        .await
        .unwrap();

    store
        .claim_task_atomic("ws-null-app", Some(&run.id), "t1", "ag-1", Some(120))
        .await
        .unwrap();
    store
        .claim_task_atomic("ws-null-app", Some(&run.id), "t2", "ag-2", Some(120))
        .await
        .unwrap();

    // Create a task-scoped CommandExecution approval with run_id = None (e.g. MCP human_request_approval)
    let task_scoped_app = store
        .create_approval(lokiro_core::ApprovalRequest {
            id: "app-null-run-cmd".to_string(),
            workspace_id: "ws-null-app".to_string(),
            run_id: None,
            task_id: Some("t2".to_string()),
            agent_id: Some("ag-2".to_string()),
            kind: lokiro_core::ApprovalKind::CommandExecution,
            title: "Run deploy script".to_string(),
            description: String::new(),
            payload: json!({}),
            status: ApprovalStatus::Pending,
            decided_by: None,
            decision_note: None,
            created_at: Utc::now(),
            decided_at: None,
        })
        .await
        .unwrap();

    // Create a workspace ContextPatch approval linked to t2 with run_id = None (must NOT be expired)
    let ctx_patch_app = store
        .create_approval(lokiro_core::ApprovalRequest {
            id: "app-null-run-ctx".to_string(),
            workspace_id: "ws-null-app".to_string(),
            run_id: None,
            task_id: Some("t2".to_string()),
            agent_id: Some("ag-2".to_string()),
            kind: lokiro_core::ApprovalKind::ContextPatch,
            title: "Patch architecture doc".to_string(),
            description: String::new(),
            payload: json!({}),
            status: ApprovalStatus::Pending,
            decided_by: None,
            decision_note: None,
            created_at: Utc::now(),
            decided_at: None,
        })
        .await
        .unwrap();

    // Failing t1 fails the run and triggers cleanup_terminated_run_tx for sibling t2.
    store
        .release_or_fail_task("ws-null-app", Some(&run.id), "t1", "ag-1", true, "worker crashed")
        .await
        .unwrap();

    assert_eq!(store.get_run(&run.id).await.unwrap().status, RunStatus::Failed);
    assert_eq!(store.get_task("t2").await.unwrap().status, TaskStatus::Ready);
    assert_eq!(
        store.get_approval(&task_scoped_app.id).await.unwrap().status,
        ApprovalStatus::Expired,
        "task-scoped approval with run_id = None must be expired when run terminates"
    );
    assert_eq!(
        store.get_approval(&ctx_patch_app.id).await.unwrap().status,
        ApprovalStatus::Pending,
        "context_patch approval must remain pending to stay in sync with context_patch_proposals"
    );
}

#[tokio::test]
async fn list_latest_timeline_returns_tail_window_in_ascending_order() {
    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-latest-tl", "/tmp/latest-tl"))
        .await
        .unwrap();

    let mut last_seq = 0i64;
    for i in 1..=350 {
        let ev = store
            .append_audit_event(
                "ws-latest-tl",
                None,
                None,
                None,
                "task.progress",
                "agent:bot",
                json!({ "index": i }),
            )
            .await
            .unwrap();
        last_seq = ev.seq;
    }

    let latest = store
        .list_latest_timeline("ws-latest-tl", None, Some(0), None, Some(50))
        .await
        .unwrap();
    assert_eq!(latest.len(), 50);
    assert_eq!(latest.last().unwrap().seq, last_seq);
    assert_eq!(latest.first().unwrap().payload["index"], 301);
    assert_eq!(latest.last().unwrap().payload["index"], 350);
    for pair in latest.windows(2) {
        assert!(pair[0].seq < pair[1].seq, "latest timeline must be sorted seq ASC");
    }
}

#[tokio::test]
async fn update_task_and_handoff_emit_task_updated_for_unlocked_standalone_parent() {
    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-unlock-ev", "/tmp/unlock-ev"))
        .await
        .unwrap();

    let parent1 = make_task(
        "p-upd",
        "ws-unlock-ev",
        TaskStatus::Blocked,
        IsolationMode::SharedLock,
        &["src/**"],
    );
    let child1 = make_task(
        "c-upd",
        "ws-unlock-ev",
        TaskStatus::Ready,
        IsolationMode::SharedLock,
        &["src/a.rs"],
    );
    store.create_task(parent1).await.unwrap();
    store.create_task(child1.clone()).await.unwrap();
    store
        .create_edge(TaskEdge {
            id: "edge-upd".to_string(),
            workspace_id: "ws-unlock-ev".to_string(),
            from_task_id: "p-upd".to_string(),
            to_task_id: "c-upd".to_string(),
            kind: EdgeKind::HardDependency,
            condition: None,
            created_at: Utc::now(),
        })
        .await
        .unwrap();

    // 1. Completing c-upd via update_task unlocks p-upd AND emits task.updated for p-upd.
    store
        .update_task(
            "c-upd",
            TaskUpdatePatch {
                status: Some(TaskStatus::Done),
                expected_version: Some(child1.version),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert_eq!(store.get_task("p-upd").await.unwrap().status, TaskStatus::Ready);
    let tl1 = store
        .list_timeline("ws-unlock-ev", None, Some(0), Some("task.updated"), Some(50))
        .await
        .unwrap();
    let p1_ev = tl1
        .iter()
        .find(|ev| ev.task_id.as_deref() == Some("p-upd"))
        .expect("expected task.updated audit event for standalone parent unlocked by update_task");
    assert_eq!(p1_ev.payload["status"], "ready");
    assert_eq!(p1_ev.payload["previous_status"], "blocked");
    assert_eq!(p1_ev.payload["completed_task_id"], "c-upd");

    // 2. Completing c-ho via standalone submit_task_handoff unlocks p-ho AND emits task.updated.
    let parent2 = make_task(
        "p-ho",
        "ws-unlock-ev",
        TaskStatus::Blocked,
        IsolationMode::SharedLock,
        &["src/**"],
    );
    let mut child2 = make_task(
        "c-ho",
        "ws-unlock-ev",
        TaskStatus::Ready,
        IsolationMode::SharedLock,
        &["src/b.rs"],
    );
    child2.approval_policy = ApprovalPolicy::None;
    store.create_task(parent2).await.unwrap();
    store.create_task(child2).await.unwrap();
    store
        .create_edge(TaskEdge {
            id: "edge-ho".to_string(),
            workspace_id: "ws-unlock-ev".to_string(),
            from_task_id: "p-ho".to_string(),
            to_task_id: "c-ho".to_string(),
            kind: EdgeKind::HardDependency,
            condition: None,
            created_at: Utc::now(),
        })
        .await
        .unwrap();
    store
        .register_agent(AgentInfo {
            id: "ag-ho".to_string(),
            workspace_id: "ws-unlock-ev".to_string(),
            name: "ag-ho".to_string(),
            provider: AgentProvider::Mock,
            transport: AgentTransport::InProcess,
            status: AgentStatus::Idle,
            capabilities: vec!["code".to_string()],
            current_task_id: None,
            last_heartbeat_at: Utc::now(),
            metadata: json!({}),
            registered_at: Utc::now(),
        })
        .await
        .unwrap();
    store
        .claim_task_atomic("ws-unlock-ev", None, "c-ho", "ag-ho", Some(120))
        .await
        .unwrap();
    store
        .submit_task_handoff("ws-unlock-ev", None, "c-ho", "ag-ho", "finished", None, false)
        .await
        .unwrap();

    assert_eq!(store.get_task("p-ho").await.unwrap().status, TaskStatus::Ready);
    let tl2 = store
        .list_timeline("ws-unlock-ev", None, Some(0), Some("task.updated"), Some(50))
        .await
        .unwrap();
    let p2_ev = tl2
        .iter()
        .find(|ev| ev.task_id.as_deref() == Some("p-ho"))
        .expect("expected task.updated audit event for standalone parent unlocked by handoff");
    assert_eq!(p2_ev.payload["status"], "ready");
    assert_eq!(p2_ev.payload["previous_status"], "blocked");
    assert_eq!(p2_ev.payload["completed_task_id"], "c-ho");
}

#[tokio::test]
async fn create_subtask_enforces_git_worktree_and_conflict_records_crud() {
    use lokiro_store::{WorktreeConflictStatus, WorktreeMergeConflictRecord};

    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-wt-enf", "/tmp/wt-enf"))
        .await
        .unwrap();

    // Even when parent is SharedLock, agent subtasks and default None subtasks enforce GitWorktree.
    let parent = make_task(
        "p-shared",
        "ws-wt-enf",
        TaskStatus::Ready,
        IsolationMode::SharedLock,
        &["src/**"],
    );
    store.create_task(parent).await.unwrap();

    let agent_sub_coerced = store
        .create_subtask(CreateSubtaskInput {
            workspace_id: "ws-wt-enf".to_string(),
            parent_task_id: "p-shared".to_string(),
            title: "Agent Subtask".to_string(),
            description: "Should use git_worktree".to_string(),
            created_by_type: TaskAuthorType::Agent,
            created_by_id: "planner".to_string(),
            priority: None,
            isolation_mode: Some(IsolationMode::SharedLock),
            approval_policy: None,
            write_scope: vec!["src/a.rs".to_string()],
            read_scope: vec![],
            preferred_provider: None,
            edge_kind: None,
            metadata: None,
        })
        .await
        .unwrap();
    assert_eq!(
        agent_sub_coerced.task.isolation_mode,
        IsolationMode::GitWorktree
    );

    let default_sub = store
        .create_subtask(CreateSubtaskInput {
            workspace_id: "ws-wt-enf".to_string(),
            parent_task_id: "p-shared".to_string(),
            title: "Default Subtask".to_string(),
            description: "None defaults to git_worktree".to_string(),
            created_by_type: TaskAuthorType::Human,
            created_by_id: "human_director".to_string(),
            priority: None,
            isolation_mode: None,
            approval_policy: None,
            write_scope: vec!["src/b.rs".to_string()],
            read_scope: vec![],
            preferred_provider: None,
            edge_kind: None,
            metadata: None,
        })
        .await
        .unwrap();
    assert_eq!(default_sub.task.isolation_mode, IsolationMode::GitWorktree);

    let ro_sub = store
        .create_subtask(CreateSubtaskInput {
            workspace_id: "ws-wt-enf".to_string(),
            parent_task_id: "p-shared".to_string(),
            title: "ReadOnly Subtask".to_string(),
            description: "Preserves read_only".to_string(),
            created_by_type: TaskAuthorType::Agent,
            created_by_id: "planner".to_string(),
            priority: None,
            isolation_mode: Some(IsolationMode::ReadOnly),
            approval_policy: None,
            write_scope: vec![],
            read_scope: vec!["src/**".to_string()],
            preferred_provider: None,
            edge_kind: None,
            metadata: None,
        })
        .await
        .unwrap();
    assert_eq!(ro_sub.task.isolation_mode, IsolationMode::ReadOnly);

    // WorktreeMergeConflictRecord CRUD + ensure_conflict_channel
    let tasks = store.list_tasks("ws-wt-enf", None).await.unwrap();
    let edges = store.list_edges("ws-wt-enf").await.unwrap();
    let plan = compile_workflow(
        &tasks,
        &edges,
        &["p-shared".to_string()],
        &CompileOptions {
            entry_task_ids: vec!["p-shared".to_string()],
            max_parallel_per_wave: None,
            include_pinned_context: true,
        },
    )
    .unwrap();
    let (run, _, _) = store
        .start_run("ws-wt-enf", plan, "human_director")
        .await
        .unwrap();

    let ch = store
        .ensure_conflict_channel(
            "ws-wt-enf",
            &run.id,
            "conflict:a+b",
            "Resolve conflict",
            vec![agent_sub_coerced.task.id.clone(), default_sub.task.id.clone()],
            40,
        )
        .await
        .unwrap();
    let ch_again = store
        .ensure_conflict_channel(
            "ws-wt-enf",
            &run.id,
            "conflict:a+b",
            "Resolve conflict",
            vec![agent_sub_coerced.task.id.clone(), default_sub.task.id.clone()],
            40,
        )
        .await
        .unwrap();
    assert_eq!(ch.id, ch_again.id);

    let now = Utc::now();
    let rec = store
        .upsert_worktree_merge_conflict(WorktreeMergeConflictRecord {
            id: "conf-1".to_string(),
            workspace_id: "ws-wt-enf".to_string(),
            run_id: run.id.clone(),
            incoming_task_id: default_sub.task.id.clone(),
            incoming_agent_id: Some("ag-b".to_string()),
            counterparty_task_id: Some(agent_sub_coerced.task.id.clone()),
            counterparty_agent_id: Some("ag-a".to_string()),
            branch: "lokiro/run/b".to_string(),
            target_branch: "main".to_string(),
            worktree_path: "/tmp/wt-enf/.lokiro/worktrees/run/b".to_string(),
            conflicted_files: vec!["src/shared.rs".to_string()],
            conflict_channel_id: Some(ch.id.clone()),
            status: WorktreeConflictStatus::Resolving,
            rounds_attempted: 0,
            resolved_merge_sha: None,
            resolution_summary: None,
            last_error: None,
            created_at: now,
            updated_at: now,
            resolved_at: None,
        })
        .await
        .unwrap();
    assert_eq!(rec.status, WorktreeConflictStatus::Resolving);

    let updated = store
        .update_worktree_merge_conflict_status(
            "conf-1",
            WorktreeConflictStatus::Resolved,
            Some(1),
            Some("deadbeef1234"),
            Some("Both agents agreed on merge"),
            None,
        )
        .await
        .unwrap();
    assert_eq!(updated.status, WorktreeConflictStatus::Resolved);
    assert_eq!(updated.rounds_attempted, 1);
    assert_eq!(updated.resolved_merge_sha.as_deref(), Some("deadbeef1234"));
    assert!(updated.resolved_at.is_some());

    let listed = store
        .list_worktree_merge_conflicts("ws-wt-enf", Some(&run.id))
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].conflicted_files, vec!["src/shared.rs".to_string()]);
}

#[tokio::test]
async fn migration_0008_conflict_indexes_and_explain_query_plan() {
    let store = Store::in_memory().await.unwrap();

    // Verify all 4 composite indexes from 0008_conflict_query_indexes.sql exist.
    let index_names: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'index' AND name IN (
            'idx_audit_ws_event_seq',
            'idx_audit_run_task_seq',
            'idx_worktree_conflicts_run_task_status',
            'idx_messages_channel_created_desc'
        ) ORDER BY name",
    )
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert_eq!(
        index_names,
        vec![
            "idx_audit_run_task_seq",
            "idx_audit_ws_event_seq",
            "idx_messages_channel_created_desc",
            "idx_worktree_conflicts_run_task_status",
        ]
    );

    let explain = |sql: &str| {
        let pool = store.pool().clone();
        let query = format!("EXPLAIN QUERY PLAN {sql}");
        async move {
            let rows = sqlx::query(&query).fetch_all(&pool).await.unwrap();
            rows.iter()
                .map(|r| r.get::<String, _>("detail"))
                .collect::<Vec<_>>()
                .join(" | ")
        }
    };

    let plan_ws_event = explain(
        "SELECT * FROM audit_events WHERE workspace_id = 'ws-1' AND event_type = 'worktree.merged' AND seq > 0 ORDER BY seq DESC LIMIT 32",
    )
    .await;
    assert!(
        plan_ws_event.contains("idx_audit_ws_event_seq"),
        "expected idx_audit_ws_event_seq in plan: {plan_ws_event}"
    );
    assert!(
        !plan_ws_event.contains("TEMP B-TREE"),
        "unexpected temp B-tree in plan: {plan_ws_event}"
    );

    let plan_run_task = explain(
        "SELECT agent_id FROM audit_events WHERE run_id = 'run-1' AND task_id = 't-1' AND workspace_id = 'ws-1' AND agent_id IS NOT NULL AND TRIM(agent_id) != '' ORDER BY seq DESC LIMIT 1",
    )
    .await;
    assert!(
        plan_run_task.contains("idx_audit_run_task_seq"),
        "expected idx_audit_run_task_seq in plan: {plan_run_task}"
    );
    assert!(
        !plan_run_task.contains("TEMP B-TREE"),
        "unexpected temp B-tree in plan: {plan_run_task}"
    );

    let plan_active_conflict = explain(
        "SELECT * FROM worktree_merge_conflicts WHERE run_id = 'run-1' AND incoming_task_id = 't-1' AND status IN ('resolving', 'escalated', 'failed') ORDER BY +created_at DESC LIMIT 1",
    )
    .await;
    assert!(
        plan_active_conflict.contains("idx_worktree_conflicts_run_task_status"),
        "expected idx_worktree_conflicts_run_task_status in plan: {plan_active_conflict}"
    );

    let plan_recent_msgs = explain(
        "SELECT * FROM discussion_messages WHERE channel_id = 'ch-1' ORDER BY created_at DESC LIMIT 20",
    )
    .await;
    assert!(
        plan_recent_msgs.contains("idx_messages_channel_created_desc"),
        "expected idx_messages_channel_created_desc in plan: {plan_recent_msgs}"
    );
    assert!(
        !plan_recent_msgs.contains("TEMP B-TREE"),
        "unexpected temp B-tree in plan: {plan_recent_msgs}"
    );
}

#[tokio::test]
async fn worktree_conflict_single_update_utf8_truncation_and_list_limit() {
    use chrono::Duration as ChronoDuration;
    use lokiro_store::{WorktreeConflictStatus, WorktreeMergeConflictRecord};

    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-copt", "/tmp/ws-copt"))
        .await
        .unwrap();
    let task = store
        .create_task(make_task(
            "t-inc",
            "ws-copt",
            TaskStatus::Ready,
            IsolationMode::GitWorktree,
            &["src/**"],
        ))
        .await
        .unwrap();
    let plan = compile_workflow(
        std::slice::from_ref(&task),
        &[],
        std::slice::from_ref(&task.id),
        &CompileOptions {
            entry_task_ids: vec![task.id.clone()],
            max_parallel_per_wave: None,
            include_pinned_context: true,
        },
    )
    .unwrap();
    let (run, _, _) = store
        .start_run("ws-copt", plan, "human_director")
        .await
        .unwrap();

    // Updating a missing conflict must return NotFound.
    let missing = store
        .update_worktree_merge_conflict_status(
            "missing-conflict",
            WorktreeConflictStatus::Failed,
            None,
            None,
            None,
            Some("boom"),
        )
        .await;
    assert!(matches!(missing, Err(LokiroError::NotFound(_))));

    // Upsert with oversized multi-byte UTF-8 summary (> 8 KiB) and error (> 4 KiB).
    let long_summary = "解决冲突摘要-UTF8边界验证-".repeat(600);
    let long_error = "合并错误详情-UTF8边界验证-".repeat(400);
    assert!(long_summary.len() > 8 * 1024);
    assert!(long_error.len() > 4 * 1024);

    let now = Utc::now();
    let inserted = store
        .upsert_worktree_merge_conflict(WorktreeMergeConflictRecord {
            id: "conf-trunc".to_string(),
            workspace_id: "ws-copt".to_string(),
            run_id: run.id.clone(),
            incoming_task_id: task.id.clone(),
            incoming_agent_id: Some("ag-1".to_string()),
            counterparty_task_id: None,
            counterparty_agent_id: None,
            branch: "lokiro/run/inc".to_string(),
            target_branch: "main".to_string(),
            worktree_path: "/tmp/wt/inc".to_string(),
            conflicted_files: vec!["src/lib.rs".to_string()],
            conflict_channel_id: None,
            status: WorktreeConflictStatus::Resolving,
            rounds_attempted: 1,
            resolved_merge_sha: None,
            resolution_summary: Some(long_summary.clone()),
            last_error: Some(long_error.clone()),
            created_at: now,
            updated_at: now,
            resolved_at: None,
        })
        .await
        .unwrap();
    let inserted_summary = inserted.resolution_summary.as_deref().unwrap();
    let inserted_error = inserted.last_error.as_deref().unwrap();
    assert!(inserted_summary.len() <= 8 * 1024);
    assert!(inserted_summary.ends_with("... [truncated]"));
    assert!(inserted_error.len() <= 4 * 1024);
    assert!(inserted_error.ends_with("... [truncated]"));

    // Partial update preserves untouched columns (rounds_attempted, summary, last_error, resolved_at).
    let escalated = store
        .update_worktree_merge_conflict_status(
            "conf-trunc",
            WorktreeConflictStatus::Escalated,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(escalated.status, WorktreeConflictStatus::Escalated);
    assert_eq!(escalated.rounds_attempted, 1);
    assert_eq!(escalated.resolution_summary.as_deref(), Some(inserted_summary));
    assert_eq!(escalated.last_error.as_deref(), Some(inserted_error));
    assert!(escalated.resolved_at.is_none());

    // Update with oversized error truncates safely.
    let failed = store
        .update_worktree_merge_conflict_status(
            "conf-trunc",
            WorktreeConflictStatus::Failed,
            Some(2),
            None,
            None,
            Some(&long_error),
        )
        .await
        .unwrap();
    assert_eq!(failed.rounds_attempted, 2);
    assert!(failed.last_error.as_deref().unwrap().len() <= 4 * 1024);
    assert!(failed.last_error.as_deref().unwrap().ends_with("... [truncated]"));

    // Transitioning to Resolved with last_error=None clears last_error and populates resolved_at.
    let resolved = store
        .update_worktree_merge_conflict_status(
            "conf-trunc",
            WorktreeConflictStatus::Resolved,
            Some(3),
            Some("abc123def"),
            Some(&long_summary),
            None,
        )
        .await
        .unwrap();
    assert_eq!(resolved.status, WorktreeConflictStatus::Resolved);
    assert_eq!(resolved.rounds_attempted, 3);
    assert_eq!(resolved.resolved_merge_sha.as_deref(), Some("abc123def"));
    assert!(resolved.resolution_summary.as_deref().unwrap().len() <= 8 * 1024);
    assert!(resolved.last_error.is_none());
    assert!(resolved.resolved_at.is_some());

    // Insert 204 additional conflicts (205 total) to verify workspace-wide default cap (200)
    // while run-scoped listing remains complete.
    for i in 0..204 {
        let ts = now + ChronoDuration::seconds(i + 1);
        store
            .upsert_worktree_merge_conflict(WorktreeMergeConflictRecord {
                id: format!("conf-bulk-{i:03}"),
                workspace_id: "ws-copt".to_string(),
                run_id: run.id.clone(),
                incoming_task_id: task.id.clone(),
                incoming_agent_id: None,
                counterparty_task_id: None,
                counterparty_agent_id: None,
                branch: format!("lokiro/run/b-{i}"),
                target_branch: "main".to_string(),
                worktree_path: format!("/tmp/wt/{i}"),
                conflicted_files: vec![],
                conflict_channel_id: None,
                status: WorktreeConflictStatus::Resolved,
                rounds_attempted: 1,
                resolved_merge_sha: None,
                resolution_summary: None,
                last_error: None,
                created_at: ts,
                updated_at: ts,
                resolved_at: Some(ts),
            })
            .await
            .unwrap();
    }

    let ws_capped = store
        .list_worktree_merge_conflicts("ws-copt", None)
        .await
        .unwrap();
    assert_eq!(ws_capped.len(), 200);
    assert_eq!(ws_capped[0].id, "conf-bulk-203");

    let run_full = store
        .list_worktree_merge_conflicts("ws-copt", Some(&run.id))
        .await
        .unwrap();
    assert_eq!(run_full.len(), 205);
}

#[tokio::test]
async fn targeted_conflict_projection_queries_work() {
    use chrono::Duration as ChronoDuration;
    use lokiro_core::SenderType;
    use lokiro_store::{WorktreeConflictStatus, WorktreeMergeConflictRecord};

    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-proj", "/tmp/ws-proj"))
        .await
        .unwrap();
    let t1 = store
        .create_task(make_task(
            "t-p1",
            "ws-proj",
            TaskStatus::Ready,
            IsolationMode::GitWorktree,
            &["a/**"],
        ))
        .await
        .unwrap();
    let t2 = store
        .create_task(make_task(
            "t-p2",
            "ws-proj",
            TaskStatus::Ready,
            IsolationMode::GitWorktree,
            &["b/**"],
        ))
        .await
        .unwrap();
    let plan = compile_workflow(
        &[t1.clone(), t2.clone()],
        &[],
        &[t1.id.clone(), t2.id.clone()],
        &CompileOptions {
            entry_task_ids: vec![t1.id.clone(), t2.id.clone()],
            max_parallel_per_wave: None,
            include_pinned_context: true,
        },
    )
    .unwrap();
    let (run, _, _) = store
        .start_run("ws-proj", plan, "human_director")
        .await
        .unwrap();

    // 1. find_active_worktree_merge_conflict ignores Resolved and returns latest unresolved record.
    assert!(
        store
            .find_active_worktree_merge_conflict(&run.id, &t1.id)
            .await
            .unwrap()
            .is_none()
    );

    let t0 = Utc::now();
    store
        .upsert_worktree_merge_conflict(WorktreeMergeConflictRecord {
            id: "c-resolved".to_string(),
            workspace_id: "ws-proj".to_string(),
            run_id: run.id.clone(),
            incoming_task_id: t1.id.clone(),
            incoming_agent_id: None,
            counterparty_task_id: None,
            counterparty_agent_id: None,
            branch: "lokiro/r/1".to_string(),
            target_branch: "main".to_string(),
            worktree_path: "/tmp/w1".to_string(),
            conflicted_files: vec!["a.rs".to_string()],
            conflict_channel_id: None,
            status: WorktreeConflictStatus::Resolved,
            rounds_attempted: 1,
            resolved_merge_sha: Some("sha1".to_string()),
            resolution_summary: None,
            last_error: None,
            created_at: t0,
            updated_at: t0,
            resolved_at: Some(t0),
        })
        .await
        .unwrap();
    assert!(
        store
            .find_active_worktree_merge_conflict(&run.id, &t1.id)
            .await
            .unwrap()
            .is_none()
    );

    store
        .upsert_worktree_merge_conflict(WorktreeMergeConflictRecord {
            id: "c-older-escalated".to_string(),
            workspace_id: "ws-proj".to_string(),
            run_id: run.id.clone(),
            incoming_task_id: t1.id.clone(),
            incoming_agent_id: None,
            counterparty_task_id: None,
            counterparty_agent_id: None,
            branch: "lokiro/r/1".to_string(),
            target_branch: "main".to_string(),
            worktree_path: "/tmp/w1".to_string(),
            conflicted_files: vec!["a.rs".to_string()],
            conflict_channel_id: None,
            status: WorktreeConflictStatus::Escalated,
            rounds_attempted: 1,
            resolved_merge_sha: None,
            resolution_summary: None,
            last_error: None,
            created_at: t0 + ChronoDuration::seconds(1),
            updated_at: t0 + ChronoDuration::seconds(1),
            resolved_at: None,
        })
        .await
        .unwrap();
    store
        .upsert_worktree_merge_conflict(WorktreeMergeConflictRecord {
            id: "c-latest-resolving".to_string(),
            workspace_id: "ws-proj".to_string(),
            run_id: run.id.clone(),
            incoming_task_id: t1.id.clone(),
            incoming_agent_id: None,
            counterparty_task_id: None,
            counterparty_agent_id: None,
            branch: "lokiro/r/1".to_string(),
            target_branch: "main".to_string(),
            worktree_path: "/tmp/w1".to_string(),
            conflicted_files: vec!["a.rs".to_string()],
            conflict_channel_id: None,
            status: WorktreeConflictStatus::Resolving,
            rounds_attempted: 2,
            resolved_merge_sha: None,
            resolution_summary: None,
            last_error: None,
            created_at: t0 + ChronoDuration::seconds(2),
            updated_at: t0 + ChronoDuration::seconds(2),
            resolved_at: None,
        })
        .await
        .unwrap();

    let active = store
        .find_active_worktree_merge_conflict(&run.id, &t1.id)
        .await
        .unwrap()
        .expect("should find latest unresolved conflict");
    assert_eq!(active.id, "c-latest-resolving");
    assert!(
        store
            .find_active_worktree_merge_conflict(&run.id, &t2.id)
            .await
            .unwrap()
            .is_none()
    );

    // 2. find_latest_task_agent_id returns the most recent non-empty agent_id for (ws, run, task).
    assert!(
        store
            .find_latest_task_agent_id("ws-proj", &run.id, &t1.id)
            .await
            .unwrap()
            .is_none()
    );
    store
        .append_audit_event(
            "ws-proj",
            Some(&run.id),
            Some(&t1.id),
            Some("agent-initial"),
            "task.claimed",
            "agent:agent-initial",
            json!({}),
        )
        .await
        .unwrap();
    store
        .append_audit_event(
            "ws-proj",
            Some(&run.id),
            Some(&t2.id),
            Some("agent-other-task"),
            "task.claimed",
            "agent:agent-other-task",
            json!({}),
        )
        .await
        .unwrap();
    store
        .append_audit_event(
            "ws-proj",
            Some(&run.id),
            Some(&t1.id),
            Some("agent-final"),
            "task.handoff",
            "agent:agent-final",
            json!({}),
        )
        .await
        .unwrap();
    store
        .append_audit_event(
            "ws-proj",
            Some(&run.id),
            Some(&t1.id),
            None,
            "approval.resolved",
            "human_director",
            json!({}),
        )
        .await
        .unwrap();
    store
        .append_audit_event(
            "ws-proj",
            Some(&run.id),
            Some(&t1.id),
            Some("   "),
            "task.note",
            "system",
            json!({}),
        )
        .await
        .unwrap();

    assert_eq!(
        store
            .find_latest_task_agent_id("ws-proj", &run.id, &t1.id)
            .await
            .unwrap()
            .as_deref(),
        Some("agent-final")
    );
    assert_eq!(
        store
            .find_latest_task_agent_id("ws-proj", &run.id, &t2.id)
            .await
            .unwrap()
            .as_deref(),
        Some("agent-other-task")
    );

    // 3. list_recent_discussion_messages returns the tail window in ascending chronological order.
    let ch = store
        .ensure_conflict_channel(
            "ws-proj",
            &run.id,
            "conflict:proj",
            "Conflict discussion",
            vec![t1.id.clone(), t2.id.clone()],
            40,
        )
        .await
        .unwrap();
    for i in 1..=8 {
        store
            .post_discussion_message(
                &ch.id,
                "system",
                "System",
                SenderType::System,
                None,
                &format!("msg-{i}"),
                None,
            )
            .await
            .unwrap();
        // Ensure strictly increasing RFC3339 timestamps across rapid inserts on Windows.
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }

    assert!(
        store
            .list_recent_discussion_messages(&ch.id, 0)
            .await
            .unwrap()
            .is_empty()
    );
    let recent = store
        .list_recent_discussion_messages(&ch.id, 3)
        .await
        .unwrap();
    let contents: Vec<&str> = recent.iter().map(|m| m.content.as_str()).collect();
    assert_eq!(contents, vec!["msg-6", "msg-7", "msg-8"]);
}

#[tokio::test]
async fn resolve_or_create_workspace_by_path_groups_same_path_and_splits_distinct_paths() {
    let store = Store::in_memory().await.unwrap();

    // First resolution creates the workspace with normalized path & basename default name.
    let (ws_a1, created_a1) = store
        .resolve_or_create_workspace_by_path(
            r"D:\Projects\Alpha-Repo\",
            None,
            Some("Alpha backend"),
            Some(IsolationMode::GitWorktree),
        )
        .await
        .unwrap();
    assert!(created_a1);
    assert_eq!(ws_a1.name, "Alpha-Repo");
    assert_eq!(ws_a1.root_path, "D:/Projects/Alpha-Repo");

    // Same working path expressed with lowercase drive, forward slashes, and \\?\ prefix reuses ws_a1.
    let (ws_a2, created_a2) = store
        .resolve_or_create_workspace_by_path(
            r"\\?\d:\projects\.\sub\..\alpha-repo/",
            Some("Ignored Rename"),
            None,
            None,
        )
        .await
        .unwrap();
    assert!(!created_a2);
    assert_eq!(ws_a2.id, ws_a1.id);

    // get_workspace_by_root also matches normalized and Windows case-insensitive forms.
    let found = store
        .get_workspace_by_root("d:/PROJECTS/alpha-repo/")
        .await
        .unwrap()
        .expect("workspace should match case-insensitively");
    assert_eq!(found.id, ws_a1.id);

    // create_workspace rejects equivalent path key with Conflict.
    let dup_err = store
        .create_workspace(make_workspace("ws-dup", "d:/projects/alpha-repo"))
        .await
        .unwrap_err();
    assert!(matches!(dup_err, LokiroError::Conflict(_)));

    // A distinct working path creates a separate workspace bucket.
    let (ws_b, created_b) = store
        .resolve_or_create_workspace_by_path("/tmp/beta-service/", Some("Beta"), None, None)
        .await
        .unwrap();
    assert!(created_b);
    assert_ne!(ws_b.id, ws_a1.id);
    assert_eq!(ws_b.root_path, "/tmp/beta-service");
    assert_eq!(ws_b.name, "Beta");

    // Tasks across multiple workspaces are retrieved in a single query via list_all_workspace_tasks.
    store
        .create_task(make_task(
            "t-a1",
            &ws_a1.id,
            TaskStatus::Ready,
            IsolationMode::GitWorktree,
            &["src/**"],
        ))
        .await
        .unwrap();
    store
        .create_task(make_task(
            "t-b1",
            &ws_b.id,
            TaskStatus::Running,
            IsolationMode::GitWorktree,
            &["api/**"],
        ))
        .await
        .unwrap();

    let all_tasks = store.list_all_workspace_tasks().await.unwrap();
    assert_eq!(all_tasks.len(), 2);
    assert!(all_tasks.iter().any(|t| t.id == "t-a1" && t.workspace_id == ws_a1.id));
    assert!(all_tasks.iter().any(|t| t.id == "t-b1" && t.workspace_id == ws_b.id));
}

#[tokio::test]
async fn consolidate_duplicate_path_workspaces_migrates_tasks_and_sessions() {
    use lokiro_store::SharedSessionRecord;

    let store = Store::in_memory().await.unwrap();
    let t1 = "2026-01-01T00:00:00Z";
    let t2 = "2026-01-02T00:00:00Z";

    // Simulate two historical unnormalized workspace rows pointing to the same Windows path.
    sqlx::query(
        "INSERT INTO workspaces (id, name, root_path, description, default_isolation, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind("ws-legacy-1")
    .bind("Legacy Primary")
    .bind(r"D:\Workspace\DemoRepo\")
    .bind(Some("first"))
    .bind("git_worktree")
    .bind(t1)
    .bind(t1)
    .execute(store.pool())
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO workspaces (id, name, root_path, description, default_isolation, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind("ws-legacy-2")
    .bind("Legacy Duplicate")
    .bind("d:/workspace/demorepo")
    .bind(Some("second"))
    .bind("git_worktree")
    .bind(t2)
    .bind(t2)
    .execute(store.pool())
    .await
    .unwrap();

    store
        .create_task(make_task(
            "task-primary",
            "ws-legacy-1",
            TaskStatus::Ready,
            IsolationMode::GitWorktree,
            &[],
        ))
        .await
        .unwrap();
    store
        .create_task(make_task(
            "task-dup",
            "ws-legacy-2",
            TaskStatus::InReview,
            IsolationMode::GitWorktree,
            &[],
        ))
        .await
        .unwrap();

    // Create colliding context doc slugs on both workspaces to verify collision-safe migration.
    let now = Utc::now();
    for (doc_id, ws_id) in [("doc-p", "ws-legacy-1"), ("doc-d", "ws-legacy-2")] {
        store
            .create_context_doc(
                MasterContextDoc {
                    id: doc_id.to_string(),
                    workspace_id: ws_id.to_string(),
                    slug: "architecture".to_string(),
                    title: format!("Doc {doc_id}"),
                    content: "content".to_string(),
                    version: 1,
                    pinned: true,
                    tags: vec![],
                    updated_by: "human".to_string(),
                    created_at: now,
                    updated_at: now,
                },
                "init",
            )
            .await
            .unwrap();
    }

    // Attach shared sessions to the duplicate workspace.
    store
        .upsert_shared_session(SharedSessionRecord {
            scope_key: "ws:ws-legacy-2".to_string(),
            parent_task_id: "task-dup".to_string(),
            conversation_id: "conv-dup-1".to_string(),
            provider: AgentProvider::Antigravity,
            transport: AgentTransport::AntigravityConversation,
            model: Some("gemini-pro-orchestrator-neon".to_string()),
            turns_json: json!([]),
            updated_at: now,
        })
        .await
        .unwrap();

    let consolidated = store.consolidate_duplicate_path_workspaces().await.unwrap();
    assert_eq!(consolidated, 1);

    // Only canonical primary workspace remains, with normalized root_path.
    let workspaces = store.list_workspaces().await.unwrap();
    assert_eq!(workspaces.len(), 1);
    assert_eq!(workspaces[0].id, "ws-legacy-1");
    assert_eq!(workspaces[0].root_path, "D:/Workspace/DemoRepo");

    // Both tasks now belong to ws-legacy-1.
    let tasks = store.list_tasks("ws-legacy-1", None).await.unwrap();
    assert_eq!(tasks.len(), 2);
    assert!(tasks.iter().any(|t| t.id == "task-primary"));
    assert!(tasks.iter().any(|t| t.id == "task-dup"));

    // Both context docs preserved without slug collision.
    let docs = store.list_context_docs("ws-legacy-1").await.unwrap();
    assert_eq!(docs.len(), 2);

    // Shared session migrated to primary workspace scope.
    let ws_sessions = store
        .list_shared_sessions_for_workspace("ws-legacy-1")
        .await
        .unwrap();
    assert_eq!(ws_sessions.len(), 1);
    assert_eq!(ws_sessions[0].scope_key, "ws:ws-legacy-1");
    assert_eq!(ws_sessions[0].conversation_id, "conv-dup-1");

    // Re-running consolidation is idempotent (0 duplicates left).
    assert_eq!(
        store.consolidate_duplicate_path_workspaces().await.unwrap(),
        0
    );
}

#[tokio::test]
async fn shared_sessions_queries_filter_strictly_by_scope_and_workspace() {
    use lokiro_store::SharedSessionRecord;

    let store = Store::in_memory().await.unwrap();
    let ws1 = store
        .create_workspace(make_workspace("ws-sess-1", "/tmp/ws-sess-1"))
        .await
        .unwrap();
    let ws2 = store
        .create_workspace(make_workspace("ws-sess-2", "/tmp/ws-sess-2"))
        .await
        .unwrap();

    let t1 = store
        .create_task(make_task(
            "t-s1",
            &ws1.id,
            TaskStatus::Ready,
            IsolationMode::GitWorktree,
            &[],
        ))
        .await
        .unwrap();
    let t2 = store
        .create_task(make_task(
            "t-s2",
            &ws2.id,
            TaskStatus::Ready,
            IsolationMode::GitWorktree,
            &[],
        ))
        .await
        .unwrap();

    let plan1 = compile_workflow(
        std::slice::from_ref(&t1),
        &[],
        &[],
        &CompileOptions {
            entry_task_ids: vec![t1.id.clone()],
            max_parallel_per_wave: None,
            include_pinned_context: false,
        },
    )
    .unwrap();
    let (run1, _, _) = store.start_run(&ws1.id, plan1, "tester").await.unwrap();

    let plan2 = compile_workflow(
        std::slice::from_ref(&t2),
        &[],
        &[],
        &CompileOptions {
            entry_task_ids: vec![t2.id.clone()],
            max_parallel_per_wave: None,
            include_pinned_context: false,
        },
    )
    .unwrap();
    let (run2, _, _) = store.start_run(&ws2.id, plan2, "tester").await.unwrap();

    let now = Utc::now();
    // Workspace 1 has ws-level, ws+run-level, and legacy run-level shared sessions.
    for (scope, parent, cid) in [
        (format!("ws:{}", ws1.id), "t-s1", "conv-ws1-base"),
        (format!("ws:{}:run:{}", ws1.id, run1.id), "t-s1", "conv-ws1-nsrun"),
        (run1.id.clone(), "t-s1", "conv-ws1-run"),
        (format!("ws:{}", ws2.id), "t-s2", "conv-ws2-base"),
        (run2.id.clone(), "t-s2", "conv-ws2-run"),
    ] {
        store
            .upsert_shared_session(SharedSessionRecord {
                scope_key: scope,
                parent_task_id: parent.to_string(),
                conversation_id: cid.to_string(),
                provider: AgentProvider::Antigravity,
                transport: AgentTransport::AntigravityConversation,
                model: Some("gemini-pro-orchestrator-neon".to_string()),
                turns_json: json!([]),
                updated_at: now,
            })
            .await
            .unwrap();
    }

    let scope_only = store
        .list_shared_sessions_for_scope(&format!("ws:{}", ws1.id))
        .await
        .unwrap();
    assert_eq!(scope_only.len(), 1);
    assert_eq!(scope_only[0].conversation_id, "conv-ws1-base");

    let ws1_sessions = store.list_shared_sessions_for_workspace(&ws1.id).await.unwrap();
    let ws1_cids: Vec<&str> = ws1_sessions
        .iter()
        .map(|r| r.conversation_id.as_str())
        .collect();
    assert_eq!(ws1_sessions.len(), 3);
    assert!(ws1_cids.contains(&"conv-ws1-base"));
    assert!(ws1_cids.contains(&"conv-ws1-nsrun"));
    assert!(ws1_cids.contains(&"conv-ws1-run"));
    assert!(!ws1_cids.contains(&"conv-ws2-base"));
    assert!(!ws1_cids.contains(&"conv-ws2-run"));

    let ws2_sessions = store.list_shared_sessions_for_workspace(&ws2.id).await.unwrap();
    assert_eq!(ws2_sessions.len(), 2);
    assert!(ws2_sessions.iter().all(|r| r.parent_task_id == "t-s2"));
}

#[tokio::test]
async fn advance_run_waves_gates_wave_advancement_on_pending_merges_and_conflicts() {
    use lokiro_core::{ApprovalKind, ApprovalRequest};
    use lokiro_store::{
        PendingWorktreeMergeRecord, WorktreeConflictStatus, WorktreeMergeConflictRecord,
    };

    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-gate", "/tmp/gate"))
        .await
        .unwrap();
    store
        .register_agent(make_agent("w-gate", "ws-gate"))
        .await
        .unwrap();

    let mut parent = make_task(
        "p-gate",
        "ws-gate",
        TaskStatus::Ready,
        IsolationMode::GitWorktree,
        &["src/**"],
    );
    parent.approval_policy = ApprovalPolicy::None;
    store.create_task(parent).await.unwrap();

    let child = store
        .create_subtask(CreateSubtaskInput {
            workspace_id: "ws-gate".to_string(),
            parent_task_id: "p-gate".to_string(),
            title: "Leaf Child".to_string(),
            description: "Child task with pending merge".to_string(),
            created_by_type: TaskAuthorType::Agent,
            created_by_id: "planner".to_string(),
            priority: None,
            isolation_mode: Some(IsolationMode::GitWorktree),
            approval_policy: Some(ApprovalPolicy::None),
            write_scope: vec!["src/a.rs".to_string()],
            read_scope: Vec::new(),
            preferred_provider: None,
            edge_kind: None,
            metadata: None,
        })
        .await
        .unwrap();

    let tasks = store.list_tasks("ws-gate", None).await.unwrap();
    let edges = store.list_edges("ws-gate",).await.unwrap();
    let plan = compile_workflow(
        &tasks,
        &edges,
        &["p-gate".to_string()],
        &CompileOptions {
            entry_task_ids: vec!["p-gate".to_string()],
            max_parallel_per_wave: None,
            include_pinned_context: false,
        },
    )
    .unwrap();
    assert_eq!(plan.waves.len(), 2);

    let (run, _, _) = store
        .start_run("ws-gate", plan, "human_director")
        .await
        .unwrap();

    // Register a pending worktree merge BEFORE child finishes and gets approved.
    let now = Utc::now();
    store
        .upsert_pending_worktree_merge(PendingWorktreeMergeRecord {
            run_id: run.id.clone(),
            task_id: child.task.id.clone(),
            repo_root: "/tmp/gate".to_string(),
            worktree_path: "/tmp/gate/.lokiro/wt/child".to_string(),
            branch: "lokiro/gate/child".to_string(),
            target_branch: "main".to_string(),
            created_at: now,
        })
        .await
        .unwrap();

    store
        .claim_task_atomic("ws-gate", Some(&run.id), &child.task.id, "w-gate", Some(120))
        .await
        .unwrap();
    let handoff = store
        .submit_task_handoff(
            "ws-gate",
            Some(&run.id),
            &child.task.id,
            "w-gate",
            "Child finished",
            None,
            false,
        )
        .await
        .unwrap();
    assert_eq!(handoff.task_status, TaskStatus::InReview);
    let approval_id = handoff.approval_id.unwrap();

    // Approve child -> child becomes Done, but pending_worktree_merges must hold Wave 0!
    store
        .resolve_approval(&approval_id, true, "human_director", Some("looks good"))
        .await
        .unwrap();
    let held_pending = store.advance_run_waves(&run.id).await.unwrap();
    assert_eq!(held_pending.current_wave, 0);
    assert_eq!(held_pending.status, RunStatus::Running);
    assert_eq!(
        store.get_task("p-gate").await.unwrap().status,
        TaskStatus::Blocked
    );

    // Even if pending_worktree_merges is taken while conflict is resolving, Wave 0 stays held in Running.
    let _ = store
        .take_pending_worktree_merge(&run.id, &child.task.id)
        .await
        .unwrap();
    store
        .upsert_worktree_merge_conflict(WorktreeMergeConflictRecord {
            id: "conf-gate-1".to_string(),
            workspace_id: "ws-gate".to_string(),
            run_id: run.id.clone(),
            incoming_task_id: child.task.id.clone(),
            incoming_agent_id: Some("w-gate".to_string()),
            counterparty_task_id: None,
            counterparty_agent_id: None,
            branch: "lokiro/gate/child".to_string(),
            target_branch: "main".to_string(),
            worktree_path: "/tmp/gate/.lokiro/wt/child".to_string(),
            conflicted_files: vec!["src/a.rs".to_string()],
            conflict_channel_id: None,
            status: WorktreeConflictStatus::Resolving,
            rounds_attempted: 1,
            resolved_merge_sha: None,
            resolution_summary: None,
            last_error: None,
            created_at: now,
            updated_at: now,
            resolved_at: None,
        })
        .await
        .unwrap();

    let held_resolving = store.advance_run_waves(&run.id).await.unwrap();
    assert_eq!(held_resolving.current_wave, 0);
    assert_eq!(held_resolving.status, RunStatus::Running);
    assert_eq!(
        store.get_task("p-gate").await.unwrap().status,
        TaskStatus::Blocked
    );

    // Escalate conflict + create FileConflictOverride approval -> transitions to WaitingApproval.
    store
        .update_worktree_merge_conflict_status(
            "conf-gate-1",
            WorktreeConflictStatus::Escalated,
            Some(2),
            None,
            None,
            Some("Needs human review"),
        )
        .await
        .unwrap();
    let override_app = store
        .create_approval(ApprovalRequest {
            id: "app-override-gate".to_string(),
            workspace_id: "ws-gate".to_string(),
            run_id: Some(run.id.clone()),
            task_id: Some(child.task.id.clone()),
            agent_id: Some("w-gate".to_string()),
            kind: ApprovalKind::FileConflictOverride,
            title: "Conflict override".to_string(),
            description: "Resolve merge conflict".to_string(),
            payload: json!({ "conflict_id": "conf-gate-1" }),
            status: ApprovalStatus::Pending,
            decided_by: None,
            decision_note: None,
            created_at: Utc::now(),
            decided_at: None,
        })
        .await
        .unwrap();

    let held_escalated = store.advance_run_waves(&run.id).await.unwrap();
    assert_eq!(held_escalated.current_wave, 0);
    assert_eq!(held_escalated.status, RunStatus::WaitingApproval);
    assert_eq!(
        store.get_task("p-gate").await.unwrap().status,
        TaskStatus::Blocked
    );
    let audit = store
        .list_timeline("ws-gate", Some(&run.id), None, None, Some(50))
        .await
        .unwrap();
    assert!(
        audit.iter().any(|e| e.event_type == "run.waiting_approval"),
        "escalated conflict must emit run.waiting_approval"
    );

    // Resolving only the conflict record while FileConflictOverride approval is still pending
    // must STILL hold WaitingApproval until the pending override approval is cleared.
    store
        .update_worktree_merge_conflict_status(
            "conf-gate-1",
            WorktreeConflictStatus::Resolved,
            Some(3),
            Some("abc1234"),
            Some("Merged cleanly"),
            None,
        )
        .await
        .unwrap();
    let held_override = store.advance_run_waves(&run.id).await.unwrap();
    assert_eq!(held_override.current_wave, 0);
    assert_eq!(held_override.status, RunStatus::WaitingApproval);

    // Clear FileConflictOverride approval -> Wave 1 parent unlocks immediately!
    store
        .resolve_approval_with_options(
            &override_app.id,
            true,
            "human_director",
            Some("approved"),
            false,
        )
        .await
        .unwrap();
    let unlocked = store.advance_run_waves(&run.id).await.unwrap();
    assert_eq!(unlocked.current_wave, 1);
    assert_eq!(unlocked.status, RunStatus::Running);
    assert_eq!(
        store.get_task("p-gate").await.unwrap().status,
        TaskStatus::Ready
    );
}

#[tokio::test]
async fn advance_run_waves_holds_final_wave_completion_until_parent_pending_merge_cleared() {
    use lokiro_store::PendingWorktreeMergeRecord;

    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-final-gate", "/tmp/final-gate"))
        .await
        .unwrap();
    store
        .register_agent(make_agent("w-final", "ws-final-gate"))
        .await
        .unwrap();

    let mut parent = make_task(
        "p-final",
        "ws-final-gate",
        TaskStatus::Ready,
        IsolationMode::GitWorktree,
        &["src/**"],
    );
    parent.approval_policy = ApprovalPolicy::None;
    store.create_task(parent).await.unwrap();

    let child = store
        .create_subtask(CreateSubtaskInput {
            workspace_id: "ws-final-gate".to_string(),
            parent_task_id: "p-final".to_string(),
            title: "Leaf".to_string(),
            description: "Single leaf".to_string(),
            created_by_type: TaskAuthorType::Agent,
            created_by_id: "planner".to_string(),
            priority: None,
            isolation_mode: Some(IsolationMode::GitWorktree),
            approval_policy: Some(ApprovalPolicy::None),
            write_scope: vec!["src/leaf.rs".to_string()],
            read_scope: Vec::new(),
            preferred_provider: None,
            edge_kind: None,
            metadata: None,
        })
        .await
        .unwrap();

    let tasks = store.list_tasks("ws-final-gate", None).await.unwrap();
    let edges = store.list_edges("ws-final-gate").await.unwrap();
    let plan = compile_workflow(
        &tasks,
        &edges,
        &["p-final".to_string()],
        &CompileOptions {
            entry_task_ids: vec!["p-final".to_string()],
            max_parallel_per_wave: None,
            include_pinned_context: false,
        },
    )
    .unwrap();
    let (run, _, _) = store
        .start_run("ws-final-gate", plan, "human_director")
        .await
        .unwrap();

    // Complete & approve child so Wave 1 parent unlocks.
    store
        .claim_task_atomic(
            "ws-final-gate",
            Some(&run.id),
            &child.task.id,
            "w-final",
            Some(120),
        )
        .await
        .unwrap();
    let leaf_h = store
        .submit_task_handoff(
            "ws-final-gate",
            Some(&run.id),
            &child.task.id,
            "w-final",
            "leaf done",
            None,
            false,
        )
        .await
        .unwrap();
    store
        .resolve_approval(&leaf_h.approval_id.unwrap(), true, "human_director", None)
        .await
        .unwrap();
    assert_eq!(store.get_run(&run.id).await.unwrap().current_wave, 1);

    // Parent starts with a persisted pending worktree merge and self-submits handoff -> Done.
    store
        .upsert_pending_worktree_merge(PendingWorktreeMergeRecord {
            run_id: run.id.clone(),
            task_id: "p-final".to_string(),
            repo_root: "/tmp/final-gate".to_string(),
            worktree_path: "/tmp/final-gate/.lokiro/wt/parent".to_string(),
            branch: "lokiro/final/parent".to_string(),
            target_branch: "main".to_string(),
            created_at: Utc::now(),
        })
        .await
        .unwrap();
    store
        .claim_task_atomic("ws-final-gate", Some(&run.id), "p-final", "w-final", Some(120))
        .await
        .unwrap();
    let parent_h = store
        .submit_task_handoff(
            "ws-final-gate",
            Some(&run.id),
            "p-final",
            "w-final",
            "parent rollup complete",
            None,
            false,
        )
        .await
        .unwrap();
    assert_eq!(parent_h.task_status, TaskStatus::Done);

    // Run must NOT complete while parent merge is still pending.
    let held = store.advance_run_waves(&run.id).await.unwrap();
    assert_eq!(held.status, RunStatus::Running);
    assert!(held.finished_at.is_none());

    // Once pending merge is cleared, run immediately completes.
    let taken = store
        .take_pending_worktree_merge(&run.id, "p-final")
        .await
        .unwrap();
    assert!(taken.is_some());
    let done = store.advance_run_waves(&run.id).await.unwrap();
    assert_eq!(done.status, RunStatus::Completed);
    assert!(done.finished_at.is_some());
}

#[tokio::test]
async fn create_subtask_defaults_human_to_none_and_agent_to_on_complete() {
    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-sub-pol", "/tmp/sub-pol"))
        .await
        .unwrap();
    store
        .register_agent(make_agent("w-pol", "ws-sub-pol"))
        .await
        .unwrap();

    let root = make_task(
        "root-pol",
        "ws-sub-pol",
        TaskStatus::Ready,
        IsolationMode::GitWorktree,
        &["src/**"],
    );
    store.create_task(root).await.unwrap();

    // Human-created branch node defaults to ApprovalPolicy::None when omitted.
    let human_branch = store
        .create_subtask(CreateSubtaskInput {
            workspace_id: "ws-sub-pol".to_string(),
            parent_task_id: "root-pol".to_string(),
            title: "Human Mid-Level Branch".to_string(),
            description: "Will be decomposed into leaf subtasks".to_string(),
            created_by_type: TaskAuthorType::Human,
            created_by_id: "human_director".to_string(),
            priority: None,
            isolation_mode: None,
            approval_policy: None,
            write_scope: vec!["src/mid/**".to_string()],
            read_scope: Vec::new(),
            preferred_provider: None,
            edge_kind: None,
            metadata: None,
        })
        .await
        .unwrap();
    assert_eq!(human_branch.task.approval_policy, ApprovalPolicy::None);

    // Explicit approval_policy is still respected for human-created subtasks.
    let human_explicit = store
        .create_subtask(CreateSubtaskInput {
            workspace_id: "ws-sub-pol".to_string(),
            parent_task_id: "root-pol".to_string(),
            title: "Human Explicit Review".to_string(),
            description: "Explicitly requires OnComplete".to_string(),
            created_by_type: TaskAuthorType::Human,
            created_by_id: "human_director".to_string(),
            priority: None,
            isolation_mode: None,
            approval_policy: Some(ApprovalPolicy::OnComplete),
            write_scope: vec!["src/explicit.rs".to_string()],
            read_scope: Vec::new(),
            preferred_provider: None,
            edge_kind: None,
            metadata: None,
        })
        .await
        .unwrap();
    assert_eq!(
        human_explicit.task.approval_policy,
        ApprovalPolicy::OnComplete
    );

    // Agent-created child under human_branch still defaults to ApprovalPolicy::OnComplete.
    let agent_leaf = store
        .create_subtask(CreateSubtaskInput {
            workspace_id: "ws-sub-pol".to_string(),
            parent_task_id: human_branch.task.id.clone(),
            title: "Agent Leaf Under Human Branch".to_string(),
            description: "Leaf implementation".to_string(),
            created_by_type: TaskAuthorType::Agent,
            created_by_id: "planner".to_string(),
            priority: None,
            isolation_mode: None,
            approval_policy: None,
            write_scope: vec!["src/mid/leaf.rs".to_string()],
            read_scope: Vec::new(),
            preferred_provider: None,
            edge_kind: None,
            metadata: None,
        })
        .await
        .unwrap();
    assert_eq!(agent_leaf.task.approval_policy, ApprovalPolicy::OnComplete);

    // Verify Bottom-Up roll-up: human_branch (decomposed) auto-completes (Done),
    // while agent_leaf (leaf) still goes through Human Acceptance Gate (InReview).
    let tasks = store.list_tasks("ws-sub-pol", None).await.unwrap();
    let edges = store.list_edges("ws-sub-pol").await.unwrap();
    let plan = compile_workflow(
        &tasks,
        &edges,
        &[human_branch.task.id.clone()],
        &CompileOptions {
            entry_task_ids: vec![human_branch.task.id.clone()],
            max_parallel_per_wave: None,
            include_pinned_context: false,
        },
    )
    .unwrap();
    assert!(plan.human_confirm_task_ids.contains(&agent_leaf.task.id));
    assert!(!plan.human_confirm_task_ids.contains(&human_branch.task.id));

    let (run, _, _) = store
        .start_run("ws-sub-pol", plan, "human_director")
        .await
        .unwrap();
    store
        .claim_task_atomic(
            "ws-sub-pol",
            Some(&run.id),
            &agent_leaf.task.id,
            "w-pol",
            Some(120),
        )
        .await
        .unwrap();
    let leaf_h = store
        .submit_task_handoff(
            "ws-sub-pol",
            Some(&run.id),
            &agent_leaf.task.id,
            "w-pol",
            "leaf done",
            None,
            false,
        )
        .await
        .unwrap();
    assert_eq!(leaf_h.task_status, TaskStatus::InReview);
    store
        .resolve_approval(&leaf_h.approval_id.unwrap(), true, "human_director", None)
        .await
        .unwrap();

    // Now human_branch unlocks on Wave 1 and auto-completes to Done!
    store
        .claim_task_atomic(
            "ws-sub-pol",
            Some(&run.id),
            &human_branch.task.id,
            "w-pol",
            Some(120),
        )
        .await
        .unwrap();
    let branch_h = store
        .submit_task_handoff(
            "ws-sub-pol",
            Some(&run.id),
            &human_branch.task.id,
            "w-pol",
            "branch rollup done",
            None,
            false,
        )
        .await
        .unwrap();
    assert_eq!(branch_h.task_status, TaskStatus::Done);
    assert!(branch_h.approval_id.is_none());
    let done_run = store.advance_run_waves(&run.id).await.unwrap();
    assert_eq!(done_run.status, RunStatus::Completed);
}

#[tokio::test]
async fn delete_task_cascades_multilevel_tree_and_pure_edge_branches() {
    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-cascade-tree", "/tmp/cascade-tree"))
        .await
        .unwrap();

    // Multi-level tree: root -> child -> grandchild + cancelled_child
    let root = make_task(
        "t-root",
        "ws-cascade-tree",
        TaskStatus::Blocked,
        IsolationMode::SharedLock,
        &[],
    );
    let mut child = make_task(
        "t-child",
        "ws-cascade-tree",
        TaskStatus::Blocked,
        IsolationMode::SharedLock,
        &[],
    );
    child.parent_task_id = Some("t-root".to_string());
    let mut grandchild = make_task(
        "t-grandchild",
        "ws-cascade-tree",
        TaskStatus::Ready,
        IsolationMode::SharedLock,
        &[],
    );
    grandchild.parent_task_id = Some("t-child".to_string());
    let mut cancelled_child = make_task(
        "t-cancelled",
        "ws-cascade-tree",
        TaskStatus::Cancelled,
        IsolationMode::SharedLock,
        &[],
    );
    cancelled_child.parent_task_id = Some("t-root".to_string());

    // Pure-edge branch (parent_task_id = None): t-root -> t-edge-c1 -> t-edge-g1
    let edge_c1 = make_task(
        "t-edge-c1",
        "ws-cascade-tree",
        TaskStatus::Ready,
        IsolationMode::SharedLock,
        &[],
    );
    let edge_g1 = make_task(
        "t-edge-g1",
        "ws-cascade-tree",
        TaskStatus::Ready,
        IsolationMode::SharedLock,
        &[],
    );
    // Standalone unrelated node must survive
    let standalone = make_task(
        "t-standalone",
        "ws-cascade-tree",
        TaskStatus::Ready,
        IsolationMode::SharedLock,
        &[],
    );

    for t in [
        root,
        child,
        grandchild,
        cancelled_child,
        edge_c1,
        edge_g1,
        standalone,
    ] {
        store.create_task(t).await.unwrap();
    }

    for (eid, from, to) in [
        ("e-rc", "t-root", "t-child"),
        ("e-cg", "t-child", "t-grandchild"),
        ("e-rx", "t-root", "t-cancelled"),
        ("e-re1", "t-root", "t-edge-c1"),
        ("e-e1g1", "t-edge-c1", "t-edge-g1"),
    ] {
        store
            .create_edge(TaskEdge {
                id: eid.to_string(),
                workspace_id: "ws-cascade-tree".to_string(),
                from_task_id: from.to_string(),
                to_task_id: to.to_string(),
                kind: EdgeKind::HardDependency,
                condition: None,
                created_at: Utc::now(),
            })
            .await
            .unwrap();
    }

    let outcome = store.delete_task("t-root").await.unwrap();
    assert_eq!(outcome.workspace_id, "ws-cascade-tree");
    assert_eq!(outcome.deleted_task_ids[0], "t-root");
    assert_eq!(outcome.deleted_task_ids.len(), 6);
    for id in [
        "t-root",
        "t-child",
        "t-grandchild",
        "t-cancelled",
        "t-edge-c1",
        "t-edge-g1",
    ] {
        assert!(outcome.deleted_task_ids.iter().any(|d| d == id));
        assert!(matches!(
            store.get_task(id).await,
            Err(LokiroError::NotFound(_))
        ));
    }
    assert!(store.get_task("t-standalone").await.is_ok());
    assert!(store.list_edges("ws-cascade-tree").await.unwrap().is_empty());

    let timeline = store
        .list_timeline("ws-cascade-tree", None, Some(0), None, Some(50))
        .await
        .unwrap();
    let root_ev = timeline
        .iter()
        .find(|e| e.event_type == "task.deleted" && e.task_id.as_deref() == Some("t-root"))
        .expect("root task.deleted event");
    assert_eq!(root_ev.payload["deleted_task_ids"].as_array().unwrap().len(), 6);
    assert_eq!(root_ev.payload["cascaded_child_ids"].as_array().unwrap().len(), 5);
    let gc_ev = timeline
        .iter()
        .find(|e| e.event_type == "task.deleted" && e.task_id.as_deref() == Some("t-grandchild"))
        .expect("grandchild task.deleted event");
    assert_eq!(gc_ev.payload["parent_task_id"], "t-child");
    assert_eq!(gc_ev.payload["cascaded_from_task_id"], "t-root");
}

#[tokio::test]
async fn delete_task_protects_diamond_shared_node_until_common_ancestor_deleted() {
    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-diamond-1", "/tmp/diamond-1"))
        .await
        .unwrap();

    // Diamond 1: p1 -> shared, p2 -> shared (shared.parent_task_id = None).
    // Deleting p1 alone must preserve shared because p2 still depends on it.
    for id in ["d1-p1", "d1-p2", "d1-shared"] {
        store
            .create_task(make_task(
                id,
                "ws-diamond-1",
                TaskStatus::Ready,
                IsolationMode::SharedLock,
                &[],
            ))
            .await
            .unwrap();
    }
    for (eid, from, to) in [("ed1-1", "d1-p1", "d1-shared"), ("ed1-2", "d1-p2", "d1-shared")] {
        store
            .create_edge(TaskEdge {
                id: eid.to_string(),
                workspace_id: "ws-diamond-1".to_string(),
                from_task_id: from.to_string(),
                to_task_id: to.to_string(),
                kind: EdgeKind::HardDependency,
                condition: None,
                created_at: Utc::now(),
            })
            .await
            .unwrap();
    }

    let out1 = store.delete_task("d1-p1").await.unwrap();
    assert_eq!(out1.deleted_task_ids, vec!["d1-p1".to_string()]);
    assert!(store.get_task("d1-shared").await.is_ok());
    assert!(store.get_task("d1-p2").await.is_ok());

    // Diamond 2: top -> p1, top -> p2, p1 -> shared, p2 -> shared.
    // Deleting common ancestor top must cascade p1, p2, AND shared together.
    store
        .create_workspace(make_workspace("ws-diamond-2", "/tmp/diamond-2"))
        .await
        .unwrap();
    for id in ["d2-top", "d2-p1", "d2-p2", "d2-shared"] {
        store
            .create_task(make_task(
                id,
                "ws-diamond-2",
                TaskStatus::Ready,
                IsolationMode::SharedLock,
                &[],
            ))
            .await
            .unwrap();
    }
    for (eid, from, to) in [
        ("ed2-1", "d2-top", "d2-p1"),
        ("ed2-2", "d2-top", "d2-p2"),
        ("ed2-3", "d2-p1", "d2-shared"),
        ("ed2-4", "d2-p2", "d2-shared"),
    ] {
        store
            .create_edge(TaskEdge {
                id: eid.to_string(),
                workspace_id: "ws-diamond-2".to_string(),
                from_task_id: from.to_string(),
                to_task_id: to.to_string(),
                kind: EdgeKind::HardDependency,
                condition: None,
                created_at: Utc::now(),
            })
            .await
            .unwrap();
    }

    let out2 = store.delete_task("d2-top").await.unwrap();
    assert_eq!(out2.deleted_task_ids.len(), 4);
    for id in ["d2-top", "d2-p1", "d2-p2", "d2-shared"] {
        assert!(matches!(
            store.get_task(id).await,
            Err(LokiroError::NotFound(_))
        ));
    }
}

#[tokio::test]
async fn delete_task_terminates_safely_on_cyclic_edges() {
    use lokiro_store::repo::collect_cascade_delete_task_ids;

    // Pure algorithm checks on cycles and self-loops
    let tasks = vec![
        ("a".to_string(), None),
        ("b".to_string(), None),
        ("c".to_string(), None),
    ];
    // Attached cycle a -> b, b -> c, c -> b: b has surviving incoming parent c, terminates cleanly.
    let attached_cycle = vec![
        ("a".to_string(), "b".to_string()),
        ("b".to_string(), "c".to_string()),
        ("c".to_string(), "b".to_string()),
        ("a".to_string(), "a".to_string()),
    ];
    assert_eq!(
        collect_cascade_delete_task_ids("a", &tasks, &attached_cycle),
        vec!["a".to_string()]
    );

    // Parent-id cycle: p1.parent = p2, p2.parent = p1
    let parent_cycle = vec![
        ("p1".to_string(), Some("p2".to_string())),
        ("p2".to_string(), Some("p1".to_string())),
    ];
    assert_eq!(
        collect_cascade_delete_task_ids("p1", &parent_cycle, &[]),
        vec!["p1".to_string(), "p2".to_string()]
    );

    // SQLite store check with mutual 2-cycle a -> b -> a
    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-cycle", "/tmp/cycle"))
        .await
        .unwrap();
    for id in ["cyc-a", "cyc-b"] {
        store
            .create_task(make_task(
                id,
                "ws-cycle",
                TaskStatus::Ready,
                IsolationMode::SharedLock,
                &[],
            ))
            .await
            .unwrap();
    }
    store
        .create_edge(TaskEdge {
            id: "e-ab".to_string(),
            workspace_id: "ws-cycle".to_string(),
            from_task_id: "cyc-a".to_string(),
            to_task_id: "cyc-b".to_string(),
            kind: EdgeKind::HardDependency,
            condition: None,
            created_at: Utc::now(),
        })
        .await
        .unwrap();
    store
        .create_edge(TaskEdge {
            id: "e-ba".to_string(),
            workspace_id: "ws-cycle".to_string(),
            from_task_id: "cyc-b".to_string(),
            to_task_id: "cyc-a".to_string(),
            kind: EdgeKind::SoftContext,
            condition: None,
            created_at: Utc::now(),
        })
        .await
        .unwrap();

    let outcome = store.delete_task("cyc-a").await.unwrap();
    assert_eq!(
        outcome.deleted_task_ids,
        vec!["cyc-a".to_string(), "cyc-b".to_string()]
    );
    assert!(store.list_tasks("ws-cycle", None).await.unwrap().is_empty());
}

#[tokio::test]
async fn delete_parent_cascades_child_resources_and_advances_active_run() {
    use lokiro_store::{PendingWorktreeMergeRecord, SharedSessionRecord};

    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-res-1", "/tmp/res-1"))
        .await
        .unwrap();
    store
        .create_workspace(make_workspace("ws-res-2", "/tmp/res-2"))
        .await
        .unwrap();
    store
        .register_agent(make_agent("ag-child", "ws-res-1"))
        .await
        .unwrap();

    // Graph in ws-res-1: ext-parent -> sub-parent -> sub-child
    // Deleting sub-parent cascades sub-child, cleans child's agent/approval/lease/worktree/shared_sessions,
    // and advances the active workflow run to unlock ext-parent!
    let mut ext_parent = make_task(
        "ext-parent",
        "ws-res-1",
        TaskStatus::Ready,
        IsolationMode::SharedLock,
        &["src/ext.rs"],
    );
    ext_parent.approval_policy = ApprovalPolicy::None;
    let mut sub_parent = make_task(
        "sub-parent",
        "ws-res-1",
        TaskStatus::Ready,
        IsolationMode::SharedLock,
        &["src/sub_p.rs"],
    );
    sub_parent.parent_task_id = Some("ext-parent".to_string());
    let mut sub_child = make_task(
        "sub-child",
        "ws-res-1",
        TaskStatus::Ready,
        IsolationMode::SharedLock,
        &["src/sub_c.rs"],
    );
    sub_child.parent_task_id = Some("sub-parent".to_string());
    store.create_task(ext_parent).await.unwrap();
    store.create_task(sub_parent).await.unwrap();
    store.create_task(sub_child).await.unwrap();

    for (eid, from, to) in [
        ("e-ext-subp", "ext-parent", "sub-parent"),
        ("e-subp-subc", "sub-parent", "sub-child"),
    ] {
        store
            .create_edge(TaskEdge {
                id: eid.to_string(),
                workspace_id: "ws-res-1".to_string(),
                from_task_id: from.to_string(),
                to_task_id: to.to_string(),
                kind: EdgeKind::HardDependency,
                condition: None,
                created_at: Utc::now(),
            })
            .await
            .unwrap();
    }

    let tasks = store.list_tasks("ws-res-1", None).await.unwrap();
    let edges = store.list_edges("ws-res-1").await.unwrap();
    let plan = compile_workflow(
        &tasks,
        &edges,
        &["ext-parent".to_string()],
        &CompileOptions {
            entry_task_ids: vec!["ext-parent".to_string()],
            max_parallel_per_wave: None,
            include_pinned_context: false,
        },
    )
    .unwrap();
    let (run, _, _) = store
        .start_run("ws-res-1", plan, "human_director")
        .await
        .unwrap();

    // Claim sub-child (Wave 0): makes ag-child busy and creates an active file lease.
    store
        .claim_task_atomic("ws-res-1", Some(&run.id), "sub-child", "ag-child", Some(120))
        .await
        .unwrap();

    // Create pending approval on sub-child.
    let child_app = store
        .create_approval(lokiro_core::ApprovalRequest {
            id: "app-sub-child".to_string(),
            workspace_id: "ws-res-1".to_string(),
            run_id: Some(run.id.clone()),
            task_id: Some("sub-child".to_string()),
            agent_id: Some("ag-child".to_string()),
            kind: lokiro_core::ApprovalKind::CommandExecution,
            title: "Child command approval".to_string(),
            description: String::new(),
            payload: json!({}),
            status: ApprovalStatus::Pending,
            decided_by: None,
            decision_note: None,
            created_at: Utc::now(),
            decided_at: None,
        })
        .await
        .unwrap();

    // Persist pending worktree merge record for sub-child.
    let now = Utc::now();
    store
        .upsert_pending_worktree_merge(PendingWorktreeMergeRecord {
            run_id: run.id.clone(),
            task_id: "sub-child".to_string(),
            repo_root: "/tmp/res-1".to_string(),
            worktree_path: "/tmp/res-1/.lokiro/worktrees/sub-child".to_string(),
            branch: "lokiro/sub-child".to_string(),
            target_branch: "main".to_string(),
            created_at: now,
        })
        .await
        .unwrap();

    // Persist shared_sessions for sub-parent across all ws-res-1 scope formats + an unrelated ws-res-2 session.
    for (scope, parent, cid) in [
        ("ws:ws-res-1".to_string(), "sub-parent", "conv-ws1-base"),
        (
            format!("ws:ws-res-1:run:{}", run.id),
            "sub-parent",
            "conv-ws1-nsrun",
        ),
        (run.id.clone(), "sub-parent", "conv-ws1-legacy-run"),
        ("ws:ws-res-2".to_string(), "sub-parent", "conv-ws2-keep"),
    ] {
        store
            .upsert_shared_session(SharedSessionRecord {
                scope_key: scope,
                parent_task_id: parent.to_string(),
                conversation_id: cid.to_string(),
                provider: AgentProvider::Codex,
                transport: AgentTransport::McpStreamableHttp,
                model: None,
                turns_json: json!([]),
                updated_at: now,
            })
            .await
            .unwrap();
    }

    let outcome = store.delete_task("sub-parent").await.unwrap();
    assert_eq!(outcome.workspace_id, "ws-res-1");
    assert_eq!(
        outcome.deleted_task_ids,
        vec!["sub-parent".to_string(), "sub-child".to_string()]
    );
    assert_eq!(outcome.expired_approval_ids, vec![child_app.id.clone()]);
    assert_eq!(outcome.orphaned_worktrees.len(), 1);
    assert_eq!(outcome.orphaned_worktrees[0].task_id, "sub-child");

    // Both sub-parent and sub-child are gone; ext-parent remains and is unlocked to Ready!
    assert!(matches!(
        store.get_task("sub-parent").await,
        Err(LokiroError::NotFound(_))
    ));
    assert!(matches!(
        store.get_task("sub-child").await,
        Err(LokiroError::NotFound(_))
    ));
    assert_eq!(
        store.get_task("ext-parent").await.unwrap().status,
        TaskStatus::Ready
    );

    // Agent freed, approval expired, leases & pending worktrees cleared, ws-res-1 shared sessions removed.
    let agent = store.get_agent("ag-child").await.unwrap();
    assert_eq!(agent.status, AgentStatus::Idle);
    assert_eq!(agent.current_task_id, None);
    assert_eq!(
        store.get_approval(&child_app.id).await.unwrap().status,
        ApprovalStatus::Expired
    );
    assert!(store.list_active_leases("ws-res-1").await.unwrap().is_empty());
    assert!(store
        .take_pending_worktree_merge(&run.id, "sub-child")
        .await
        .unwrap()
        .is_none());
    assert!(store
        .list_shared_sessions_for_workspace("ws-res-1")
        .await
        .unwrap()
        .is_empty());
    // Unrelated workspace's shared_session must be untouched!
    let ws2_sessions = store
        .list_shared_sessions_for_workspace("ws-res-2")
        .await
        .unwrap();
    assert_eq!(ws2_sessions.len(), 1);
    assert_eq!(ws2_sessions[0].conversation_id, "conv-ws2-keep");

    // Active run advanced cleanly past deleted Wave 0 (sub-child) and Wave 1 (sub-parent) to Wave 2 (ext-parent).
    let run_after = store.get_run(&run.id).await.unwrap();
    assert_eq!(run_after.status, RunStatus::Running);
    assert_eq!(run_after.current_wave, 2);
}

#[tokio::test]
async fn wave_unlock_and_run_transitions_emit_task_updated_and_progress_guards_terminal_tasks() {
    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-sync-ev", "/tmp/ws-sync-ev"))
        .await
        .unwrap();

    let parent = make_task(
        "p-ev",
        "ws-sync-ev",
        TaskStatus::Backlog,
        IsolationMode::SharedLock,
        &[],
    );
    let mut child = make_task(
        "c-ev",
        "ws-sync-ev",
        TaskStatus::Backlog,
        IsolationMode::GitWorktree,
        &["src/child.rs"],
    );
    child.parent_task_id = Some("p-ev".to_string());
    child.approval_policy = ApprovalPolicy::OnComplete;

    let mut done_parent = make_task(
        "p-done-ev",
        "ws-sync-ev",
        TaskStatus::Done,
        IsolationMode::SharedLock,
        &[],
    );
    done_parent.parent_task_id = None;

    let p = store.create_task(parent).await.unwrap();
    let c = store.create_task(child).await.unwrap();
    let _ = store.create_task(done_parent).await.unwrap();

    let edge = store
        .create_edge(TaskEdge {
            id: "e-p-c".to_string(),
            workspace_id: "ws-sync-ev".to_string(),
            from_task_id: p.id.clone(),
            to_task_id: c.id.clone(),
            kind: EdgeKind::HardDependency,
            condition: None,
            created_at: Utc::now(),
        })
        .await
        .unwrap();

    let plan = compile_workflow(
        &[p.clone(), c.clone()],
        &[edge],
        &[],
        &CompileOptions {
            entry_task_ids: vec![p.id.clone()],
            max_parallel_per_wave: None,
            include_pinned_context: false,
        },
    )
    .unwrap();

    let (run, _, _) = store
        .start_run("ws-sync-ev", plan.clone(), "human_director")
        .await
        .unwrap();

    // 1. start_run must emit task.updated events for Backlog -> Ready/Blocked transitions
    let all_start_events = store
        .list_timeline("ws-sync-ev", None, None, None, Some(100))
        .await
        .unwrap();
    let start_events = store
        .list_timeline("ws-sync-ev", Some(&run.id), None, Some("task.updated"), Some(50))
        .await
        .unwrap();
    assert!(
        start_events.iter().any(|ev| {
            ev.task_id.as_deref() == Some("c-ev")
                && ev.payload["status"] == "ready"
                && ev.payload["previous_status"] == "backlog"
        }),
        "expected task.updated ready for child on start_run; got: {start_events:?}; all={all_start_events:?}; waves={:?}",
        plan.waves
    );
    assert!(
        start_events.iter().any(|ev| {
            ev.task_id.as_deref() == Some("p-ev")
                && ev.payload["status"] == "blocked"
                && ev.payload["previous_status"] == "backlog"
        }),
        "expected task.updated blocked for parent on start_run; got: {start_events:?}"
    );

    // 2. Claim child, report active progress, handoff to in_review -> subsequent progress must be rejected
    store
        .register_agent(make_agent("ag-ev", "ws-sync-ev"))
        .await
        .unwrap();
    store
        .claim_task_atomic("ws-sync-ev", Some(&run.id), "c-ev", "ag-ev", Some(120))
        .await
        .unwrap();
    store
        .report_task_progress("ws-sync-ev", Some(&run.id), "c-ev", "ag-ev", Some(40), "working")
        .await
        .unwrap();
    let handoff = store
        .submit_task_handoff(
            "ws-sync-ev",
            Some(&run.id),
            "c-ev",
            "ag-ev",
            "child done",
            None,
            true,
        )
        .await
        .unwrap();
    assert_eq!(handoff.task_status, TaskStatus::InReview);

    let err_in_review = store
        .report_task_progress(
            "ws-sync-ev",
            Some(&run.id),
            "c-ev",
            "ag-ev",
            Some(90),
            "stale progress",
        )
        .await
        .expect_err("report_task_progress must reject in_review tasks");
    assert!(matches!(err_in_review, LokiroError::Conflict(_)));

    // 3. Approve child -> advance_run_waves unlocks parent wave 1 and emits task.updated (reason=wave_unlocked)
    let app_id = handoff.approval_id.expect("approval id");
    store
        .resolve_approval(&app_id, true, "human_director", Some("LGTM"))
        .await
        .unwrap();

    let err_done = store
        .report_task_progress(
            "ws-sync-ev",
            Some(&run.id),
            "c-ev",
            "ag-ev",
            Some(99),
            "stale progress after done",
        )
        .await
        .expect_err("report_task_progress must reject done tasks");
    assert!(matches!(err_done, LokiroError::Conflict(_)));

    let all_updates = store
        .list_timeline("ws-sync-ev", Some(&run.id), None, Some("task.updated"), Some(100))
        .await
        .unwrap();
    assert!(
        all_updates.iter().any(|ev| {
            ev.task_id.as_deref() == Some("p-ev")
                && ev.payload["status"] == "ready"
                && ev.payload["previous_status"] == "blocked"
                && ev.payload["wave_index"] == 1
                && ev.payload["reason"] == "wave_unlocked"
        }),
        "expected task.updated wave_unlocked for parent; got: {all_updates:?}"
    );
}

#[tokio::test]
async fn workspace_antigravity_project_id_persistence_update_and_consolidation() {
    let store = Store::in_memory().await.unwrap();

    // 1. Create workspace with antigravity_project_id and verify round-trip persistence.
    let mut ws1 = make_workspace("ws-beluga", r"D:\Users\Desktop\home\code\coding_space");
    ws1.name = "beluga-claw".to_string();
    ws1.antigravity_project_id = Some("  proj-beluga-1  ".to_string());
    let created = store.create_workspace(ws1).await.unwrap();
    assert_eq!(
        created.antigravity_project_id.as_deref(),
        Some("proj-beluga-1")
    );
    let fetched = store.get_workspace("ws-beluga").await.unwrap();
    assert_eq!(
        fetched.antigravity_project_id.as_deref(),
        Some("proj-beluga-1")
    );

    // 2. Create sibling child path workspace (must not collide with parent).
    let mut ws2 = make_workspace("ws-lokiro", r"D:\Users\Desktop\home\code\coding_space\lokiro");
    ws2.name = "lokiro".to_string();
    store.create_workspace(ws2).await.unwrap();

    // 3. update_workspace updates name, root_path (with uniqueness check), isolation, and project ID.
    let conflict = store
        .update_workspace(
            "ws-beluga",
            WorkspaceUpdatePatch {
                root_path: Some("d:/users/desktop/home/code/coding_space/lokiro/".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect_err("updating root_path to an existing workspace key must fail");
    assert!(matches!(conflict, LokiroError::Conflict(_)));

    let updated = store
        .update_workspace(
            "ws-beluga",
            WorkspaceUpdatePatch {
                name: Some("beluga-claw-renamed".to_string()),
                description: Some(Some("Updated desc".to_string())),
                default_isolation: Some(IsolationMode::GitWorktree),
                antigravity_project_id: Some(Some("proj-beluga-2".to_string())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(updated.name, "beluga-claw-renamed");
    assert_eq!(updated.description.as_deref(), Some("Updated desc"));
    assert_eq!(updated.default_isolation, IsolationMode::GitWorktree);
    assert_eq!(
        updated.antigravity_project_id.as_deref(),
        Some("proj-beluga-2")
    );

    // 4. Clearing antigravity_project_id via set_workspace_antigravity_project_id(None) clears column.
    let cleared = store
        .set_workspace_antigravity_project_id("ws-beluga", None)
        .await
        .unwrap();
    assert_eq!(cleared.antigravity_project_id, None);
    let set_again = store
        .set_workspace_antigravity_project_id("ws-beluga", Some("proj-beluga-3"))
        .await
        .unwrap();
    assert_eq!(
        set_again.antigravity_project_id.as_deref(),
        Some("proj-beluga-3")
    );

    // 5. Consolidating duplicate-path workspaces preserves non-empty antigravity_project_id from duplicate.
    let now_str = Utc::now().to_rfc3339();
    sqlx::query(
        r#"
        INSERT INTO workspaces (id, name, root_path, description, default_isolation, antigravity_project_id, created_at, updated_at)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?)
        "#,
    )
    .bind("ws-lokiro-dup")
    .bind("lokiro-dup")
    .bind(r"d:\USERS\Desktop\home\code\coding_space\lokiro\")
    .bind(Option::<String>::None)
    .bind("git_worktree")
    .bind(Some("proj-lokiro-preserved"))
    .bind(&now_str)
    .bind(&now_str)
    .execute(store.pool())
    .await
    .unwrap();

    let count = store.consolidate_duplicate_path_workspaces().await.unwrap();
    assert_eq!(count, 1);
    let primary = store.get_workspace("ws-lokiro").await.unwrap();
    assert_eq!(
        primary.antigravity_project_id.as_deref(),
        Some("proj-lokiro-preserved")
    );
}
