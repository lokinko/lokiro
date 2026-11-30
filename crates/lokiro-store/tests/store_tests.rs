use std::sync::Arc;

use chrono::Utc;
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;

use lokiro_core::{
    AgentInfo, AgentProvider, AgentStatus, AgentTransport, ApprovalPolicy, ApprovalStatus,
    CompileOptions, DiscoveryPolicy, EdgeKind, IsolationMode, LokiroError, MasterContextDoc,
    PatchStatus, RunStatus, TaskEdge, TaskNode, TaskStatus, UnmetUpstreamStrategy, Workspace,
    compile_workflow,
};
use lokiro_store::{Store, TaskUpdatePatch};

fn make_workspace(id: &str, root: &str) -> Workspace {
    let now = Utc::now();
    Workspace {
        id: id.to_string(),
        name: format!("Workspace {id}"),
        root_path: root.to_string(),
        description: Some("Test workspace".to_string()),
        default_isolation: IsolationMode::SharedLock,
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
            unmet_upstream_strategy: UnmetUpstreamStrategy::BlockAndWarn,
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
    assert_eq!(steps[0].status, TaskStatus::Ready);
    assert_eq!(steps[1].status, TaskStatus::Blocked);
    assert!(!channels.is_empty());

    // Human Director can post interjection in any channel
    let ch = &channels[0];
    let msg = store
        .post_human_interjection(&ch.id, "Director", "Prioritize safety.", None)
        .await
        .unwrap();
    assert_eq!(msg.content, "Prioritize safety.");

    // Worker claims and finishes Wave 0 (t1) -> automatically unlocks Wave 1 (t2)
    let claimed1 = store
        .claim_next_ready_task("ws-run", Some(&run.id), "worker", None, Some(120))
        .await
        .unwrap()
        .expect("t1 should be claimed");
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
    assert_eq!(handoff1.unlocked_downstream_task_ids, vec!["t2"]);

    let run_mid = store.get_run(&run.id).await.unwrap();
    assert_eq!(run_mid.current_wave, 1);

    // Worker claims and hands off t2 (ApprovalPolicy::OnComplete -> InReview + ApprovalRequest)
    store
        .claim_task_atomic("ws-run", Some(&run.id), "t2", "worker", Some(120))
        .await
        .unwrap();
    let handoff2 = store
        .submit_task_handoff("ws-run", Some(&run.id), "t2", "worker", "t2 ready", None, false)
        .await
        .unwrap();
    assert_eq!(handoff2.task_status, TaskStatus::InReview);
    let approval_id = handoff2.approval_id.expect("approval should be created");

    // Resolve approval -> t2 transitions to Done and workflow run completes
    let resolved = store
        .resolve_approval(&approval_id, true, "Director", Some("LGTM"))
        .await
        .unwrap();
    assert_eq!(resolved.status, ApprovalStatus::Approved);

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
