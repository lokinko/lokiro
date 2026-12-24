use std::sync::Arc;

use chrono::Utc;
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;

use lokiro_core::{
    AgentInfo, AgentProvider, AgentStatus, AgentTransport, ApprovalPolicy, ApprovalStatus, CompileOptions, ConnectorProfile, DialogueAdjustmentRecord, DialogueTriageAction, DialogueTriageDecision, DiscoveryPolicy, EdgeKind, ExecutionMode, IncrementalDialogueNote, IsolationMode, LokiroError,
    MasterContextDoc, PatchStatus, ReasoningEffort, RunMode, RunStatus, TaskAuthorType, TaskEdge, TaskNode, TaskStatus, Workspace, compile_workflow,
};
use lokiro_store::{ ConnectorProfilePatch, CreateSubtaskInput, Store, TaskUpdatePatch, WorkspaceUpdatePatch };

fn make_workspace(id: &str, root: &str) -> Workspace {
    let now = Utc::now();
    Workspace {
        id: id.to_string(), name: format!("Workspace {id}"), root_path: root.to_string(), description: Some("Test workspace".to_string()), default_isolation: IsolationMode::SharedLock, default_run_mode: RunMode::Default, default_execution_mode: ExecutionMode::SequentialSingleWindow, antigravity_project_id: None, created_at: now, updated_at: now,
    }
}

fn make_agent(id: &str, ws_id: &str) -> AgentInfo {
    let now = Utc::now();
    AgentInfo {
        id: id.to_string(), workspace_id: ws_id.to_string(), name: format!("Agent {id}"), provider: AgentProvider::Codex, transport: AgentTransport::McpStreamableHttp,
        status: AgentStatus::Idle, capabilities: vec!["rust".to_string()], current_task_id: None, last_heartbeat_at: now, metadata: json!({}), registered_at: now,
    }
}

fn make_task(id: &str, ws_id: &str, status: TaskStatus, isolation: IsolationMode, scope: &[&str]) -> TaskNode {
    let now = Utc::now();
    TaskNode {
        id: id.to_string(), workspace_id: ws_id.to_string(), title: format!("Task {id}"), description: format!("Desc {id}"), status, priority: 10, isolation_mode: isolation,
        approval_policy: ApprovalPolicy::None, discovery_policy: DiscoveryPolicy::default(), write_scope: scope.iter().map(|s| (*s).to_string()).collect(),
        read_scope: Vec::new(), context_doc_ids: Vec::new(), assigned_agent_id: None, preferred_provider: None, created_by_type: TaskAuthorType::Human,
        created_by_id: "human_director".to_string(), parent_task_id: None, kanban_column: "ready".to_string(), position_x: 0.0, position_y: 0.0, version: 1, metadata: json!({}), created_at: now, updated_at: now,
    }
}

async fn seed_ws(ws_id: &str, root: &str, agents: &[&str]) -> Store {
    let store = Store::in_memory().await.unwrap();
    store.create_workspace(make_workspace(ws_id, root)).await.unwrap();
    for a in agents { reg_agent(&store, a, ws_id).await; }
    store
}
fn make_edge(id: impl Into<String>, ws_id: impl Into<String>, from: impl Into<String>, to: impl Into<String>, kind: EdgeKind) -> TaskEdge {
    TaskEdge { id: id.into(), workspace_id: ws_id.into(), from_task_id: from.into(), to_task_id: to.into(), kind, condition: None, created_at: Utc::now() }
}
fn make_approval(id: impl Into<String>, ws_id: impl Into<String>, run_id: Option<&str>, task_id: Option<&str>, agent_id: Option<&str>, kind: lokiro_core::ApprovalKind, title: impl Into<String>) -> lokiro_core::ApprovalRequest {
    lokiro_core::ApprovalRequest { id: id.into(), workspace_id: ws_id.into(), run_id: run_id.map(Into::into), task_id: task_id.map(Into::into), agent_id: agent_id.map(Into::into), kind, title: title.into(), description: "".into(), payload: json!({}), status: ApprovalStatus::Pending, decided_by: None, decision_note: None, created_at: Utc::now(), decided_at: None }
}
fn compile_opts(entries: &[&str]) -> CompileOptions {
    CompileOptions { entry_task_ids: entries.iter().map(|s| (*s).to_string()).collect(), include_pinned_context: true }
}
async fn add_task(store: &Store, id: &str, ws_id: &str, status: TaskStatus, iso: IsolationMode, scope: &[&str]) -> TaskNode {
    store.create_task(make_task(id, ws_id, status, iso, scope)).await.unwrap()
}
async fn add_edge(store: &Store, id: impl Into<String>, ws_id: impl Into<String>, from: impl Into<String>, to: impl Into<String>, kind: EdgeKind) -> TaskEdge {
    store.create_edge(make_edge(id, ws_id, from, to, kind)).await.unwrap()
}
async fn reg_agent(store: &Store, id: &str, ws_id: &str) { store.register_agent(make_agent(id, ws_id)).await.unwrap(); }
#[allow(clippy::too_many_arguments)]
async fn add_approval(store: &Store, id: impl Into<String>, ws_id: impl Into<String>, run_id: Option<&str>, task_id: Option<&str>, agent_id: Option<&str>, kind: lokiro_core::ApprovalKind, title: impl Into<String>) -> lokiro_core::ApprovalRequest { store.create_approval(make_approval(id, ws_id, run_id, task_id, agent_id, kind, title)).await.unwrap() }

#[tokio::test]
async fn in_memory_migrations_and_crud_work() {
    let store = Store::in_memory().await.unwrap();
    let table_names: Vec<String> = sqlx::query(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE '_sqlx%' ORDER BY name",
    ).fetch_all(store.pool()).await.unwrap().into_iter().map(|r| r.get("name")).collect();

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

    let ws = store.create_workspace(make_workspace("ws-1", "/tmp/repo-crud")).await.unwrap();
    assert_eq!(store.get_workspace(&ws.id).await.unwrap().name, ws.name);

    let t1 = add_task(&store, "t1", "ws-1", TaskStatus::Ready, IsolationMode::SharedLock, &["src/**"]).await;
    let updated = store.update_task(&t1.id, TaskUpdatePatch { title: Some("Updated T1".to_string()), expected_version: Some(1), ..Default::default() }).await.unwrap();
    assert_eq!(updated.version, 2);
    assert_eq!(updated.title, "Updated T1");

    // Stale expected_version fails with Conflict
    let conflict = store.update_task(&t1.id, TaskUpdatePatch { title: Some("Stale".to_string()), expected_version: Some(1), ..Default::default() }).await.unwrap_err();
    assert!(matches!(conflict, LokiroError::Conflict(_)));
}

#[tokio::test]
async fn concurrent_claim_task_atomic_has_single_winner() {
    let temp_dir = std::env::temp_dir().join(format!("lokiro-race-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let db_path = temp_dir.join("lokiro.db");

    let store = Arc::new(Store::connect_path(&db_path).await.unwrap());
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode").fetch_one(store.pool()).await.unwrap();
    assert_eq!(mode.to_lowercase(), "wal");

    store.create_workspace(make_workspace("ws-race", "/tmp/race")).await.unwrap();
    add_task(&store, "target-task", "ws-race", TaskStatus::Ready, IsolationMode::SharedLock, &["crates/lokiro-core/**"]).await;

    let agent_count = 8;
    for i in 0..agent_count { reg_agent(&store, &format!("agent-{i}"), "ws-race").await; }

    let mut handles = Vec::with_capacity(agent_count);
    for i in 0..agent_count {
        let s = Arc::clone(&store);
        handles.push(tokio::spawn(async move { s.claim_task_atomic("ws-race", None, "target-task", &format!("agent-{i}"), Some(300)).await }));
    }

    let mut winners = 0usize;
    let mut conflicts = 0usize;
    for h in handles {
        match h.await.unwrap() {
            Ok(claimed) => { winners += 1; assert_eq!(claimed.task.status, TaskStatus::Claimed); assert_eq!(claimed.leases.len(), 1); }
            Err(LokiroError::Conflict(_)) => conflicts += 1, Err(other) => panic!("unexpected error in race: {other:?}"),
        }
    }

    assert_eq!(winners, 1);
    assert_eq!(conflicts, agent_count - 1);

    drop(store);
    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[tokio::test]
async fn claim_task_atomic_enforces_overlapping_file_leases() {
    let store = seed_ws("ws-lease", "/tmp/lease", &[]).await;
    reg_agent(&store, "a1", "ws-lease").await;
    reg_agent(&store, "a2", "ws-lease").await;

    add_task(&store, "t1", "ws-lease", TaskStatus::Ready, IsolationMode::SharedLock, &["crates/lokiro-core/**"]).await;
    add_task(&store, "t2", "ws-lease", TaskStatus::Ready, IsolationMode::SharedLock, &["crates/lokiro-core/src/compiler.rs"],).await;

    // Agent 1 claims t1 -> acquires exclusive lease on crates/lokiro-core/**
    store.claim_task_atomic("ws-lease", None, "t1", "a1", Some(300)).await.unwrap();

    // Agent 2 tries to claim overlapping t2 -> rejected with LeaseDenied
    let err = store.claim_task_atomic("ws-lease", None, "t2", "a2", Some(300)).await.unwrap_err();
    assert!(matches!(err, LokiroError::LeaseDenied(_)));

    // After Agent 1 submits handoff, t1's leases are released and Agent 2 can claim t2
    store.submit_task_handoff("ws-lease", None, "t1", "a1", "Completed t1", None, false).await.unwrap();

    let claimed_t2 = store.claim_task_atomic("ws-lease", None, "t2", "a2", Some(300)).await.unwrap();
    assert_eq!(claimed_t2.task.status, TaskStatus::Claimed);
}

#[tokio::test]
async fn optimistic_context_version_conflict_supersedes_stale_proposal() {
    let store = seed_ws("ws-ctx", "/tmp/ctx", &[]).await;
    reg_agent(&store, "agent-doc", "ws-ctx").await;

    let now = Utc::now();
    let doc = store.create_context_doc(
            MasterContextDoc {
                id: "doc-1".to_string(), workspace_id: "ws-ctx".to_string(), slug: "architecture".to_string(), title: "Architecture".to_string(),
                content: "v1 content".to_string(), version: 1, pinned: true, tags: vec!["core".to_string()], updated_by: "human".to_string(), created_at: now, updated_at: now,
            },
            "initial doc",
        ).await.unwrap();

    let (proposal, _approval) = store.propose_context_patch("ws-ctx", &doc.id, 1, "agent proposed content", "add section", "needed for compiler", Some("agent-doc"), None).await.unwrap();
    assert_eq!(proposal.status, PatchStatus::Pending);

    // Human edits doc concurrently, bumping version to 2
    let (updated_doc, rev2) = store.apply_context_revision(&doc.id, 1, "human v2 content", "human edit", "human", None).await.unwrap();
    assert_eq!(updated_doc.version, 2);
    assert_eq!(rev2.version, 2);

    // Resolving the stale v1 proposal must fail with Conflict and mark it Superseded
    let err = store.resolve_context_patch(&proposal.id, true, "human", Some("ok")).await.unwrap_err();
    assert!(matches!(err, LokiroError::Conflict(_)));

    let stale = store.get_context_proposal(&proposal.id).await.unwrap();
    assert_eq!(stale.status, PatchStatus::Superseded);
}

#[tokio::test]
async fn run_dag_progression_approvals_human_interjection_and_audit_ordering() {
    let store = Store::in_memory().await.unwrap();
    let mut rx = store.subscribe_audit();

    store.create_workspace(make_workspace("ws-run", "/tmp/run")).await.unwrap();
    reg_agent(&store, "worker", "ws-run").await;

    let t1 = make_task("t1", "ws-run", TaskStatus::Ready, IsolationMode::SharedLock, &["a/**"]);
    let mut t2 = make_task("t2", "ws-run", TaskStatus::Backlog, IsolationMode::SharedLock, &["b/**"]);
    t2.approval_policy = ApprovalPolicy::OnComplete;
    store.create_task(t1.clone()).await.unwrap();
    store.create_task(t2.clone()).await.unwrap();

    let edge = make_edge("e1".to_string(), "ws-run".to_string(), "t1".to_string(), "t2".to_string(), EdgeKind::HardDependency);
    store.create_edge(edge.clone()).await.unwrap();

    let plan = compile_workflow(&[t1, t2], &[edge], &["t1".to_string()], &compile_opts(&["t1"])).unwrap();

    let (run, steps, channels) = store.start_run("ws-run", plan, "human-director").await.unwrap();
    assert_eq!(run.status, RunStatus::Running);
    // Unified Bottom-Up DAG: leaf t2 (Ready), parent t1 (Blocked)
    assert_eq!(steps[0].task_id, "t2");
    assert_eq!(steps[0].status, TaskStatus::Ready);
    assert_eq!(steps[1].task_id, "t1");
    assert_eq!(steps[1].status, TaskStatus::Blocked);
    assert!(!channels.is_empty());

    // Human Director can post interjection in any channel
    let ch = &channels[0];
    let msg = store.post_human_interjection(&ch.id, "Director", "Prioritize safety.", None).await.unwrap();
    assert_eq!(msg.content, "Prioritize safety.");

    // Worker claims leaf (t2) and hands off -> InReview + ApprovalRequest
    let claimed0 = store.claim_next_ready_task("ws-run", Some(&run.id), "worker", None, Some(120)).await.unwrap().expect("t2 should be claimed");
    assert_eq!(claimed0.task.id, "t2");

    let handoff2 = store.submit_task_handoff("ws-run", Some(&run.id), "t2", "worker", "t2 ready", None, false).await.unwrap();
    assert_eq!(handoff2.task_status, TaskStatus::InReview);
    let approval_id = handoff2.approval_id.expect("approval should be created");

    // Human confirms leaf t2 -> parent t1 unlocks to Ready!
    let resolved = store.resolve_approval(&approval_id, true, "Director", Some("LGTM")).await.unwrap();
    assert_eq!(resolved.status, ApprovalStatus::Approved);

    let run_mid = store.get_run(&run.id).await.unwrap();
    assert_eq!(run_mid.status, RunStatus::Running);
    assert_eq!(store.get_task("t1").await.unwrap().status, TaskStatus::Ready);

    // Worker claims and finishes parent t1 -> workflow run completes
    let claimed1 = store.claim_task_atomic("ws-run", Some(&run.id), "t1", "worker", Some(120)).await.unwrap();
    assert_eq!(claimed1.task.id, "t1");

    let handoff1 = store.submit_task_handoff("ws-run", Some(&run.id), "t1", "worker", "t1 finished", Some("1 file changed"), false).await.unwrap();
    assert_eq!(handoff1.task_status, TaskStatus::Done);

    let run_done = store.get_run(&run.id).await.unwrap();
    assert_eq!(run_done.status, RunStatus::Completed);

    // Audit timeline is strictly ordered by seq and matches broadcast events
    let timeline = store.list_timeline("ws-run", None, None, None, Some(100)).await.unwrap();
    assert!(!timeline.is_empty());
    for pair in timeline.windows(2) { assert!(pair[0].seq < pair[1].seq); }

    let mut broadcasted = Vec::new();
    while let Ok(ev) = rx.try_recv() { broadcasted.push(ev); }
    assert_eq!(broadcasted.len(), timeline.len());
    assert_eq!(broadcasted.iter().map(|e| e.seq).collect::<Vec<_>>(), timeline.iter().map(|e| e.seq).collect::<Vec<_>>());
}

#[tokio::test]
async fn connector_profiles_crud_persists_model_and_effort() {
    let store = seed_ws("ws-conn", "/tmp/conn", &[]).await;

    let now = Utc::now();
    let created = store.create_connector_profile(ConnectorProfile {
            id: "prof-1".to_string(), workspace_id: "ws-conn".to_string(), name: "Codex High Reviewer".to_string(), provider: AgentProvider::Codex,
            transport: AgentTransport::McpStreamableHttp, model: Some("codex/gpt-6.2-sol".to_string()), effort: Some(ReasoningEffort::High),
            roles: vec!["reviewer".to_string(), "backend".to_string()], mcp_server_name: "lokiro".to_string(), custom_mcp_url: None, extra_config: json!({"sandbox": "workspace-write"}), enabled: true, created_at: now, updated_at: now,
        }).await.unwrap();
    assert_eq!(created.model.as_deref(), Some("codex/gpt-6.2-sol"));
    assert_eq!(created.effort, Some(ReasoningEffort::High));

    let list = store.list_connector_profiles("ws-conn").await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].roles, vec!["reviewer", "backend"]);

    let updated = store.update_connector_profile("prof-1", ConnectorProfilePatch { model: Some(Some("o3".to_string())), effort: Some(Some(ReasoningEffort::XHigh)), enabled: Some(false), ..Default::default() }).await.unwrap();
    assert_eq!(updated.model.as_deref(), Some("o3"));
    assert_eq!(updated.effort, Some(ReasoningEffort::XHigh));
    assert!(!updated.enabled);

    store.delete_connector_profile("prof-1").await.unwrap();
    assert!(store.list_connector_profiles("ws-conn").await.unwrap().is_empty());
}

#[tokio::test]
async fn subtask_guardrails_max_three_per_layer_and_single_agent_layer() {
    let store = seed_ws("ws-hier", "/tmp/hier", &[]).await;

    let human_root = make_task("human-root", "ws-hier", TaskStatus::Ready, IsolationMode::SharedLock, &["src/**"]);
    store.create_task(human_root).await.unwrap();

    // Agent can create up to 3 child subtasks under a human-created node
    let mut created_ids = Vec::new();
    for idx in 1..=3 {
        let res = store.create_subtask(CreateSubtaskInput {
                workspace_id: "ws-hier".to_string(), parent_task_id: "human-root".to_string(), title: format!("Leaf Case {idx}"),
                description: format!("Optimize leaf case {idx}"), created_by_type: TaskAuthorType::Agent, created_by_id: "planner-agent".to_string(), priority: None,
                isolation_mode: Some(IsolationMode::GitWorktree), approval_policy: None, write_scope: vec![format!("src/case_{idx}.rs")], read_scope: Vec::new(), preferred_provider: Some(AgentProvider::Antigravity), edge_kind: None, metadata: None,
            }).await.unwrap();
        assert_eq!(res.task.created_by_type, TaskAuthorType::Agent);
        assert_eq!(res.task.parent_task_id.as_deref(), Some("human-root"));
        assert_eq!(res.task.approval_policy, ApprovalPolicy::OnComplete);
        assert_eq!(res.remaining_child_slots, 3 - idx);
        created_ids.push(res.task.id);
    }

    // 4th child under the same parent is forbidden
    let err_4th = store.create_subtask(CreateSubtaskInput {
            workspace_id: "ws-hier".to_string(), parent_task_id: "human-root".to_string(), title: "Leaf Case 4".to_string(), description: "Should fail".to_string(),
            created_by_type: TaskAuthorType::Agent, created_by_id: "planner-agent".to_string(), priority: None, isolation_mode: None, approval_policy: None,
            write_scope: Vec::new(), read_scope: Vec::new(), preferred_provider: None, edge_kind: None, metadata: None,
        }).await.unwrap_err();
    assert!(matches!(err_4th, LokiroError::PolicyViolation(_)));

    // Agent cannot create a child beneath an agent-created node
    let err_nested = store.create_subtask(CreateSubtaskInput {
            workspace_id: "ws-hier".to_string(), parent_task_id: created_ids[0].clone(), title: "Grandchild Case".to_string(),
            description: "Should fail because parent is agent-created".to_string(), created_by_type: TaskAuthorType::Agent, created_by_id: "planner-agent".to_string(),
            priority: None, isolation_mode: None, approval_policy: None, write_scope: Vec::new(), read_scope: Vec::new(), preferred_provider: None, edge_kind: None, metadata: None,
        }).await.unwrap_err();
    assert!(matches!(err_nested, LokiroError::PolicyViolation(_)));
}

#[tokio::test]
async fn bottom_up_run_requires_human_confirmation_on_every_leaf_before_parent_unlocks() {
    let store = seed_ws("ws-bu", "/tmp/bu", &[]).await;
    reg_agent(&store, "w-bu", "ws-bu").await;

    let mut root = make_task("root", "ws-bu", TaskStatus::Ready, IsolationMode::SharedLock, &["src/root.rs"]);
    root.approval_policy = ApprovalPolicy::None;
    store.create_task(root).await.unwrap();

    // Create 2 leaf cases with ApprovalPolicy::None explicitly to verify compiler flag
    // `require_human_confirm_leaf_cases: true` still forces Human Confirmation Gate!
    let c1 = store.create_subtask(CreateSubtaskInput {
            workspace_id: "ws-bu".to_string(), parent_task_id: "root".to_string(), title: "Leaf 1".to_string(), description: "Leaf optimization 1".to_string(),
            created_by_type: TaskAuthorType::Agent, created_by_id: "planner".to_string(), priority: None, isolation_mode: Some(IsolationMode::GitWorktree),
            approval_policy: Some(ApprovalPolicy::None), write_scope: vec!["src/l1.rs".to_string()], read_scope: Vec::new(), preferred_provider: None, edge_kind: None, metadata: None,
        }).await.unwrap();
    let c2 = store.create_subtask(CreateSubtaskInput {
            workspace_id: "ws-bu".to_string(), parent_task_id: "root".to_string(), title: "Leaf 2".to_string(), description: "Leaf optimization 2".to_string(),
            created_by_type: TaskAuthorType::Agent, created_by_id: "planner".to_string(), priority: None, isolation_mode: Some(IsolationMode::GitWorktree),
            approval_policy: Some(ApprovalPolicy::None), write_scope: vec!["src/l2.rs".to_string()], read_scope: Vec::new(), preferred_provider: None, edge_kind: None, metadata: None,
        }).await.unwrap();

    let tasks = store.list_tasks("ws-bu", None).await.unwrap();
    let edges = store.list_edges("ws-bu").await.unwrap();
    let plan = compile_workflow(&tasks, &edges, &["root".to_string()], &compile_opts(&["root"])).unwrap();
    assert_eq!(plan.tasks.len(), 3);
    assert_eq!(plan.leaf_task_ids.len(), 2);
    assert_eq!(plan.tasks[2].task_id, "root");

    let (run, _, _) = store.start_run("ws-bu", plan, "human_director").await.unwrap();
    assert_eq!(store.get_task("root").await.unwrap().status, TaskStatus::Blocked);

    // Complete leaves (passing requires_approval = false); gate must still force InReview!
    let mut approval_ids = Vec::new();
    for leaf_id in [&c1.task.id, &c2.task.id] {
        store.claim_task_atomic("ws-bu", Some(&run.id), leaf_id, "w-bu", Some(120)).await.unwrap();
        let handoff = store.submit_task_handoff("ws-bu", Some(&run.id), leaf_id, "w-bu", "Leaf done", None, false).await.unwrap();
        assert_eq!(handoff.task_status, TaskStatus::InReview);
        approval_ids.push(handoff.approval_id.unwrap());
    }

    // Root must still be blocked until both human confirmations are approved
    assert_eq!(store.get_task("root").await.unwrap().status, TaskStatus::Blocked);
    store.resolve_approval(&approval_ids[0], true, "human_director", Some("L1 verified")).await.unwrap();
    assert_eq!(store.get_task("root").await.unwrap().status, TaskStatus::Blocked);

    store.resolve_approval(&approval_ids[1], true, "human_director", Some("L2 verified")).await.unwrap();

    // Now parent unlocks to Ready!
    let run_after = store.get_run(&run.id).await.unwrap();
    assert_eq!(run_after.status, RunStatus::Running);
    assert_eq!(store.get_task("root").await.unwrap().status, TaskStatus::Ready);

    // Complete root
    store.claim_task_atomic("ws-bu", Some(&run.id), "root", "w-bu", Some(120)).await.unwrap();
    let root_handoff = store.submit_task_handoff("ws-bu", Some(&run.id), "root", "w-bu", "Rollup complete", None, false).await.unwrap();
    assert_eq!(root_handoff.task_status, TaskStatus::Done);
    let done_run = store.advance_run(&run.id).await.unwrap();
    assert_eq!(done_run.status, RunStatus::Completed);
}

#[tokio::test]
async fn replan_run_after_decomposition_replaces_plan_with_new_ready_leaves() {
    let store = seed_ws("ws-replan", "/tmp/replan", &[]).await;
    let root = make_task("root-human", "ws-replan", TaskStatus::Ready, IsolationMode::SharedLock, &["src/**"]);
    store.create_task(root.clone()).await.unwrap();

    let initial_plan = compile_workflow(&[root], &[], &["root-human".to_string()], &compile_opts(&["root-human"])).unwrap();
    let (run, steps, _) = store.start_run("ws-replan", initial_plan, "human_director").await.unwrap();
    assert_eq!(steps.len(), 1);

    // Stage 1 decomposes root into 2 leaves
    let c1 = store.create_subtask(CreateSubtaskInput {
            workspace_id: "ws-replan".to_string(), parent_task_id: "root-human".to_string(), title: "Subtask 1".to_string(), description: "First leaf".to_string(),
            created_by_type: TaskAuthorType::Agent, created_by_id: "planner".to_string(), priority: None, isolation_mode: Some(IsolationMode::GitWorktree),
            approval_policy: None, write_scope: vec!["src/a.rs".to_string()], read_scope: Vec::new(), preferred_provider: None, edge_kind: None, metadata: None,
        }).await.unwrap();
    let c2 = store.create_subtask(CreateSubtaskInput {
            workspace_id: "ws-replan".to_string(), parent_task_id: "root-human".to_string(), title: "Subtask 2".to_string(), description: "Second leaf".to_string(),
            created_by_type: TaskAuthorType::Agent, created_by_id: "planner".to_string(), priority: None, isolation_mode: Some(IsolationMode::GitWorktree),
            approval_policy: None, write_scope: vec!["src/b.rs".to_string()], read_scope: Vec::new(), preferred_provider: None, edge_kind: None, metadata: None,
        }).await.unwrap();

    let tasks = store.list_tasks("ws-replan", None).await.unwrap();
    let edges = store.list_edges("ws-replan").await.unwrap();
    let expanded_plan = compile_workflow(&tasks, &edges, &["root-human".to_string()], &compile_opts(&["root-human"])).unwrap();

    let (replanned, new_steps, _) = store.replan_run_after_decomposition(&run.id, expanded_plan).await.unwrap();
    assert_eq!(replanned.compiled_plan.tasks.len(), 3);
    assert_eq!(new_steps.len(), 3);
    assert_eq!(store.get_task(&c1.task.id).await.unwrap().status, TaskStatus::Ready);
    assert_eq!(store.get_task(&c2.task.id).await.unwrap().status, TaskStatus::Ready);
    assert_eq!(store.get_task("root-human").await.unwrap().status, TaskStatus::Blocked);
}

#[tokio::test]
async fn delete_edge_clears_parent_task_id_and_delete_task_emits_audit() {
    let store = seed_ws("ws-del", "/tmp/del", &[]).await;

    let parent = make_task("parent-1", "ws-del", TaskStatus::Ready, IsolationMode::SharedLock, &[]);
    store.create_task(parent).await.unwrap();

    let mut child_ids = Vec::new();
    let mut edge_ids = Vec::new();
    for i in 1..=3 {
        let created = store.create_subtask(CreateSubtaskInput {
                workspace_id: "ws-del".to_string(), parent_task_id: "parent-1".to_string(), title: format!("Child {i}"), description: String::new(),
                created_by_type: TaskAuthorType::Human, created_by_id: "human_director".to_string(), priority: None, isolation_mode: None, approval_policy: None,
                write_scope: Vec::new(), read_scope: Vec::new(), preferred_provider: None, edge_kind: None, metadata: None,
            }).await.unwrap();
        child_ids.push(created.task.id);
        edge_ids.push(created.edge.id);
    }

    // 4th child is blocked by MAX_CHILDREN_PER_PARENT (3)
    let err4 = store.create_subtask(CreateSubtaskInput {
            workspace_id: "ws-del".to_string(), parent_task_id: "parent-1".to_string(), title: "Child 4".to_string(), description: String::new(),
            created_by_type: TaskAuthorType::Human, created_by_id: "human_director".to_string(), priority: None, isolation_mode: None, approval_policy: None,
            write_scope: Vec::new(), read_scope: Vec::new(), preferred_provider: None, edge_kind: None, metadata: None,
        }).await.expect_err("4th child must be rejected while 3 children are linked");
    assert!(matches!(err4, LokiroError::PolicyViolation(_)));

    // Deleting edge 0 must detach child 0 (clearing parent_task_id) and free a slot!
    store.delete_edge(&edge_ids[0]).await.unwrap();
    let detached_child = store.get_task(&child_ids[0]).await.unwrap();
    assert_eq!(detached_child.parent_task_id, None);

    // Now creating a replacement 3rd child must succeed
    let replacement = store.create_subtask(CreateSubtaskInput {
            workspace_id: "ws-del".to_string(), parent_task_id: "parent-1".to_string(), title: "Child 4 Replacement".to_string(), description: String::new(),
            created_by_type: TaskAuthorType::Human, created_by_id: "human_director".to_string(), priority: None, isolation_mode: None, approval_policy: None,
            write_scope: Vec::new(), read_scope: Vec::new(), preferred_provider: None, edge_kind: None, metadata: None,
        }).await.expect("slot must be freed after delete_edge");
    assert_eq!(replacement.remaining_child_slots, 0);

    // Deleting parent must cascade-delete all remaining attached children while preserving detached child 0.
    let outcome = store.delete_task("parent-1").await.unwrap();
    assert_eq!(outcome.workspace_id, "ws-del");
    assert!(outcome.deleted_task_ids.contains(&"parent-1".to_string()));
    assert!(outcome.deleted_task_ids.contains(&child_ids[1]));
    assert!(outcome.deleted_task_ids.contains(&child_ids[2]));
    assert!(outcome.deleted_task_ids.contains(&replacement.task.id));
    assert!(!outcome.deleted_task_ids.contains(&child_ids[0]));

    assert!(matches!(store.get_task("parent-1").await, Err(LokiroError::NotFound(_))));
    assert!(matches!(store.get_task(&child_ids[1]).await, Err(LokiroError::NotFound(_))));
    assert!(matches!(store.get_task(&child_ids[2]).await, Err(LokiroError::NotFound(_))));
    assert!(matches!(store.get_task(&replacement.task.id).await, Err(LokiroError::NotFound(_))));
    // Detached child 0 must still exist with parent_task_id == None.
    let surviving_detached = store.get_task(&child_ids[0]).await.unwrap();
    assert_eq!(surviving_detached.parent_task_id, None);

    let events = store.list_timeline("ws-del", None, Some(0), None, Some(100)).await.unwrap();
    assert!(events.iter().any(|e| e.event_type == "task.edge_deleted"));
    let root_del = events.iter().find(|e| e.event_type == "task.deleted" && e.task_id.as_deref() == Some("parent-1")).expect("root task.deleted event must be emitted");
    assert_eq!(root_del.payload["deleted_task_ids"].as_array().unwrap().len(), 4);
    assert_eq!(root_del.payload["cascaded_child_ids"].as_array().unwrap().len(), 3);
    for cid in [&child_ids[1], &child_ids[2], &replacement.task.id] {
        let child_ev = events.iter().find(|e| e.event_type == "task.deleted" && e.task_id.as_deref() == Some(cid.as_str())).expect("cascaded child task.deleted event must be emitted");
        assert_eq!(child_ev.payload["cascaded_from_task_id"], "parent-1");
    }
}

#[tokio::test]
async fn record_and_list_llm_usage_populates_defaults_and_broadcasts_audit() {
    let store = seed_ws("ws-tel", "/tmp/tel", &[]).await;
    let task = make_task("t-tel", "ws-tel", TaskStatus::Ready, IsolationMode::SharedLock, &["src/**"]);
    store.create_task(task).await.unwrap();

    let mut rx = store.subscribe_audit();
    let now = Utc::now();
    let saved = store.record_llm_usage(lokiro_core::LlmUsageRecord {
            id: String::new(), workspace_id: "ws-tel".to_string(), run_id: None, task_id: Some("t-tel".to_string()), step_id: Some("step-1".to_string()),
            agent_id: Some("agent-1".to_string()), provider: AgentProvider::Antigravity, transport: AgentTransport::AntigravityConversation,
            model: "gemini-4-neon".to_string(), phase: "executing".to_string(), input_tokens: 2_000, cache_read_tokens: 8_000, cache_write_tokens: 0, output_tokens: 1_000,
            thinking_tokens: 250, context_window: None, context_used_tokens: None, ttft_ms: Some(420), streaming_ms: Some(1_800), duration_ms: 2_400, tool_calls_count: 3,
            tool_exec_ms: 200, cost_usd: None, cache_savings_usd: None, estimated: false, metadata: json!({"source": "test"}), created_at: now,
        }).await.unwrap();

    assert!(!saved.id.is_empty());
    assert_eq!(saved.context_window, Some(1_000_000));
    assert_eq!(saved.context_used_tokens, Some(11_000));
    assert!(saved.cost_usd.is_some());
    assert!(saved.cache_savings_usd.unwrap_or(0.0) > 0.0);

    let rows = store.list_llm_usage("ws-tel", None, Some("t-tel"), None).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].cache_read_tokens, 8_000);

    let ev = rx.try_recv().expect("audit event broadcasted");
    assert_eq!(ev.event_type, "telemetry.usage_recorded");
    assert_eq!(ev.task_id.as_deref(), Some("t-tel"));
}

#[tokio::test]
async fn create_subtask_inherits_parent_context_and_preserves_explicit_metadata() {
    let store = seed_ws("ws-inh", "/tmp/inh", &[]).await;

    let mut parent = make_task("parent-inh", "ws-inh", TaskStatus::Ready, IsolationMode::SharedLock, &["crates/auth/**"]);
    parent.title = "Authentication System".to_string();
    parent.description = "Implement JWT and session refresh".to_string();
    parent.read_scope = vec!["docs/auth-spec.md".to_string()];
    parent.metadata = json!({
        "model": "pro", "effort": "high", "connector_profile_id": "prof-auth", "runtime_hint": "codex", "shared_conversation": true, "shared_conversation_id": "conv-parent-auth", "decomposition_summary": "Split into token issuer and middleware verifier"
    });
    store.create_task(parent).await.unwrap();

    // Child A leaves scope/metadata empty -> inherits scopes and parent context fields
    let child_a = store.create_subtask(CreateSubtaskInput {
            workspace_id: "ws-inh".to_string(), parent_task_id: "parent-inh".to_string(), title: "Token Issuer".to_string(), description: "Sign and rotate tokens".to_string(),
            created_by_type: TaskAuthorType::Agent, created_by_id: "planner-1".to_string(), priority: None, isolation_mode: None,
            approval_policy: Some(ApprovalPolicy::OnComplete), write_scope: vec![], read_scope: vec![], preferred_provider: None, edge_kind: None, metadata: Some(json!({ "role_tag": "worker" })),
        }).await.unwrap().task;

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
    assert_eq!(child_a.metadata["decomposition_summary"], "Split into token issuer and middleware verifier");
    assert_eq!(child_a.metadata["inherited_parent_title"], "Authentication System");
    assert_eq!(child_a.metadata["inherited_parent_description"], "Implement JWT and session refresh");
    assert_eq!(child_a.metadata["shared_context_group"], "parent-inh");

    // Child B overrides write_scope, model, and shared_conversation explicitly
    let child_b = store.create_subtask(CreateSubtaskInput {
            workspace_id: "ws-inh".to_string(), parent_task_id: "parent-inh".to_string(), title: "Middleware Verifier".to_string(),
            description: "Validate incoming bearer tokens".to_string(), created_by_type: TaskAuthorType::Agent, created_by_id: "planner-1".to_string(), priority: None,
            isolation_mode: None, approval_policy: Some(ApprovalPolicy::OnComplete), write_scope: vec!["crates/auth/middleware.rs".to_string()], read_scope: vec![],
            preferred_provider: None, edge_kind: None, metadata: Some(json!({ "model": "flash", "shared_conversation": false })),
        }).await.unwrap().task;

    assert_eq!(child_b.write_scope, vec!["crates/auth/middleware.rs".to_string()]);
    assert_eq!(child_b.metadata["model"], "flash");
    assert_eq!(child_b.metadata["shared_conversation"], false);
    assert_eq!(child_b.metadata["shared_conversation_id"], "conv-parent-auth");
    assert_eq!(child_b.metadata["decomposition_summary"], "Split into token issuer and middleware verifier");
}

#[tokio::test]
async fn replan_run_preserving_progress_keeps_active_steps_and_blocks_decomposing_ancestors() {
    let store = seed_ws("ws-replan-prog", "/tmp/replan-prog", &[]).await;
    reg_agent(&store, "w-replan", "ws-replan-prog").await;

    for (id, scope) in [
        ("root", "crates/root/**"), ("b1", "crates/b1/**"), ("b2", "crates/b2/**"),
    ] { add_task(&store, id, "ws-replan-prog", TaskStatus::Ready, IsolationMode::SharedLock, &[scope]).await; }
    for (i, down) in ["b1", "b2"].iter().enumerate() {
        add_edge(&store, format!("e-top-{i}"), "ws-replan-prog".to_string(), "root".to_string(), (*down).to_string(), EdgeKind::HardDependency).await;
    }

    // Decompose b1 first into l1_done, l1_review, l1_claimed; b2 is still decomposing initially
    let mut b1_leaf_ids = Vec::new();
    for (sub_title, scope, approval) in [
        ("l1_done", "crates/b1/done/**", ApprovalPolicy::None), ("l1_review", "crates/b1/review/**", ApprovalPolicy::OnComplete), ("l1_claimed", "crates/b1/claimed/**", ApprovalPolicy::None),
    ] {
        let created = store.create_subtask(CreateSubtaskInput {
                workspace_id: "ws-replan-prog".to_string(), parent_task_id: "b1".to_string(), title: sub_title.to_string(), description: format!("Leaf {sub_title}"),
                created_by_type: TaskAuthorType::Agent, created_by_id: "planner-1".to_string(), priority: None, isolation_mode: Some(IsolationMode::SharedLock),
                approval_policy: Some(approval), write_scope: vec![scope.to_string()], read_scope: vec![], preferred_provider: None, edge_kind: None, metadata: None,
            }).await.unwrap();
        b1_leaf_ids.push(created.task.id);
    }
    let (l1_done_id, l1_review_id, l1_claimed_id) = (b1_leaf_ids[0].clone(), b1_leaf_ids[1].clone(), b1_leaf_ids[2].clone());

    let tasks_1 = store.list_tasks("ws-replan-prog", None).await.unwrap();
    let edges_1 = store.list_edges("ws-replan-prog").await.unwrap();
    let plan_1 = compile_workflow(&tasks_1, &edges_1, &["root".to_string()], &compile_opts(&["root"])).unwrap();
    let (run, _, _) = store.start_run("ws-replan-prog", plan_1, "human_director").await.unwrap();

    // Advance l1_done -> Done, l1_review -> InReview, l1_claimed -> Claimed
    store.claim_task_atomic("ws-replan-prog", Some(&run.id), &l1_done_id, "w-replan", Some(120)).await.unwrap();
    let done_handoff = store.submit_task_handoff("ws-replan-prog", Some(&run.id), &l1_done_id, "w-replan", "Done leaf", None, false).await.unwrap();
    if let Some(aid) = done_handoff.approval_id { store.resolve_approval(&aid, true, "human_director", Some("Leaf verified")).await.unwrap(); }

    store.claim_task_atomic("ws-replan-prog", Some(&run.id), &l1_review_id, "w-replan", Some(120)).await.unwrap();
    store.submit_task_handoff("ws-replan-prog", Some(&run.id), &l1_review_id, "w-replan", "Review leaf", None, true).await.unwrap();

    store.claim_task_atomic("ws-replan-prog", Some(&run.id), &l1_claimed_id, "w-replan", Some(120)).await.unwrap();

    // Add a new leaf under b1? No, simulate b2 producing leaf l2a while another branch b3 is still decomposing.
    add_task(&store, "b3", "ws-replan-prog", TaskStatus::Ready, IsolationMode::SharedLock, &["crates/b3/**"]).await;
    add_edge(&store, "e-top-b3".to_string(), "ws-replan-prog".to_string(), "root".to_string(), "b3".to_string(), EdgeKind::HardDependency).await;
    store.create_subtask(CreateSubtaskInput {
            workspace_id: "ws-replan-prog".to_string(), parent_task_id: "b2".to_string(), title: "l2a".to_string(), description: "Leaf under b2".to_string(),
            created_by_type: TaskAuthorType::Agent, created_by_id: "planner-2".to_string(), priority: None, isolation_mode: Some(IsolationMode::SharedLock),
            approval_policy: Some(ApprovalPolicy::None), write_scope: vec!["crates/b2/leaf/**".to_string()], read_scope: vec![], preferred_provider: None, edge_kind: None, metadata: None,
        }).await.unwrap();

    let tasks_2 = store.list_tasks("ws-replan-prog", None).await.unwrap();
    let l2a_id = tasks_2.iter().find(|t| t.title == "l2a").map(|t| t.id.clone()).unwrap();
    let edges_2 = store.list_edges("ws-replan-prog").await.unwrap();
    let plan_2 = compile_workflow(&tasks_2, &edges_2, &["root".to_string()], &compile_opts(&["root"])).unwrap();

    let reset_ids = std::collections::HashSet::from(["b3".to_string()]);
    store.replan_run_preserving_progress(&run.id, plan_2, &reset_ids).await.unwrap();

    let steps_after = store.list_run_steps(&run.id).await.unwrap();
    let status_of = |tid: &str| { steps_after.iter().find(|s| s.task_id == tid).map(|s| s.status).unwrap() };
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

    let store = seed_ws("ws-sup", "/tmp/sup", &[]).await;
    reg_agent(&store, "agent-1", "ws-sup").await;
    let leaf = make_task("leaf-sup", "ws-sup", TaskStatus::Ready, IsolationMode::GitWorktree, &["src/**"]);
    store.create_task(leaf).await.unwrap();

    let plan = compile_workflow(&[store.get_task("leaf-sup").await.unwrap()], &[], &["leaf-sup".to_string()], &compile_opts(&["leaf-sup"])).unwrap();
    let (run, _, _) = store.start_run("ws-sup", plan, "human_director").await.unwrap();

    store.claim_task_atomic("ws-sup", Some(&run.id), "leaf-sup", "agent-1", Some(60)).await.unwrap();
    let handoff = store.submit_task_handoff("ws-sup", Some(&run.id), "leaf-sup", "agent-1", "Implemented v1 module; tests passed", Some("src/lib.rs (+20)"), true).await.unwrap();
    let app_id = handoff.approval_id.expect("approval created");

    // 1. Store AI summary
    let summarized = store.update_approval_ai_summary(&app_id, serde_json::json!({ "conclusion": "Implemented v1 module and passed unit tests.", "recommendation": "approve", "provider": "antigravity", "model": "flash" })).await.unwrap();
    assert_eq!(summarized.payload["ai_summary"]["conclusion"], "Implemented v1 module and passed unit tests.");

    // 2. Continue approval with supplemental instructions -> resets task & step to Ready
    let continued = store.continue_approval_with_supplement(&app_id, "human_director", "Please also add edge-case tests").await.unwrap();
    assert_eq!(continued.status, ApprovalStatus::Rejected);
    assert_eq!(continued.payload["resolution_action"], "continue_with_supplement");
    assert_eq!(continued.payload["supplement"], "Please also add edge-case tests");

    let updated_task = store.get_task("leaf-sup").await.unwrap();
    assert_eq!(updated_task.status, TaskStatus::Ready);
    assert_eq!(updated_task.metadata["latest_human_supplement"], "Please also add edge-case tests");
    assert_eq!(updated_task.metadata["human_supplements"].as_array().unwrap().len(), 1);

    let step = store.list_run_steps(&run.id).await.unwrap().into_iter().find(|s| s.task_id == "leaf-sup").unwrap();
    assert_eq!(step.status, TaskStatus::Ready);

    // 3. Also verify duplicate pending approval expiration helper semantics
    for (aid, title) in [("dup-app", "Dup"), ("main-app-2", "Main 2")] {
        store.create_approval(make_approval(aid, "ws-sup", Some(&run.id), Some("leaf-sup"), Some("agent-1"), ApprovalKind::TaskCompletion, title)).await.unwrap();
    }
    store.continue_approval_with_supplement("main-app-2", "human_director", "Second pass").await.unwrap();
    assert_eq!(store.get_approval("dup-app").await.unwrap().status, ApprovalStatus::Expired);
}

#[tokio::test]
async fn manual_task_update_syncs_kanban_run_step_leases_agents_approvals_and_dag() {
    let store = seed_ws("ws-sync", "/tmp/ws-sync", &[]).await;
    reg_agent(&store, "agent-sync", "ws-sync").await;

    let mut parent = make_task("p-sync", "ws-sync", TaskStatus::Ready, IsolationMode::SharedLock, &["src/parent.rs"]);
    parent.approval_policy = ApprovalPolicy::None;
    let mut child = make_task("c-sync", "ws-sync", TaskStatus::Ready, IsolationMode::SharedLock, &["src/child.rs"]);
    child.parent_task_id = Some("p-sync".to_string());
    child.approval_policy = ApprovalPolicy::OnComplete;

    store.create_task(parent).await.unwrap();
    store.create_task(child).await.unwrap();
    add_edge(&store, "edge-sync".to_string(), "ws-sync".to_string(), "p-sync".to_string(), "c-sync".to_string(), EdgeKind::HardDependency).await;

    let tasks = store.list_tasks("ws-sync", None).await.unwrap();
    let edges = store.list_edges("ws-sync").await.unwrap();
    let plan = compile_workflow(&tasks, &edges, &["p-sync".to_string()], &compile_opts(&["p-sync"])).unwrap();
    let (run, _, _) = store.start_run("ws-sync", plan, "human_director").await.unwrap();

    // Parent should have kanban_column synced to "blocked"
    let p_start = store.get_task("p-sync").await.unwrap();
    assert_eq!(p_start.status, TaskStatus::Blocked);
    assert_eq!(p_start.kanban_column, "blocked");

    // Claim child without passing explicit run_id -> active run is auto-resolved
    store.claim_task_atomic("ws-sync", None, "c-sync", "agent-sync", Some(120)).await.unwrap();
    let c_claimed = store.get_task("c-sync").await.unwrap();
    assert_eq!(c_claimed.status, TaskStatus::Claimed);
    assert_eq!(c_claimed.kanban_column, "claimed");
    assert_eq!(store.list_active_leases("ws-sync").await.unwrap().len(), 1);

    // Report progress without explicit run_id -> transitions task & kanban_column to running
    store.report_task_progress("ws-sync", None, "c-sync", "agent-sync", Some(30), "Working").await.unwrap();
    let c_running = store.get_task("c-sync").await.unwrap();
    assert_eq!(c_running.status, TaskStatus::Running);
    assert_eq!(c_running.kanban_column, "running");
    assert!(c_running.version > c_claimed.version);

    // Handoff into InReview creates pending approval and moves run into WaitingApproval
    let handoff = store.submit_task_handoff("ws-sync", None, "c-sync", "agent-sync", "Ready for review", None, true).await.unwrap();
    let app_id = handoff.approval_id.expect("expected pending approval");
    assert_eq!(store.get_run(&run.id).await.unwrap().status, RunStatus::WaitingApproval);

    // Manually moving child from InReview -> Ready via update_task expires pending approval,
    // clears assigned_agent_id / run_step.agent_id, and resumes run to Running.
    let c_in_review = store.get_task("c-sync").await.unwrap();
    let c_reset = store.update_task("c-sync", TaskUpdatePatch { status: Some(TaskStatus::Ready), expected_version: Some(c_in_review.version), ..Default::default() }).await.unwrap();
    assert_eq!(c_reset.status, TaskStatus::Ready);
    assert_eq!(c_reset.kanban_column, "ready");
    assert_eq!(c_reset.assigned_agent_id, None);
    assert_eq!(store.get_approval(&app_id).await.unwrap().status, ApprovalStatus::Expired);
    assert_eq!(store.get_run(&run.id).await.unwrap().status, RunStatus::Running);

    // Re-claim child, then manually mark child Done via update_task ->
    // releases leases, frees busy agent, syncs run_step to Done, and unlocks parent!
    store.claim_task_atomic("ws-sync", Some(&run.id), "c-sync", "agent-sync", Some(120)).await.unwrap();
    let c_reclaimed = store.get_task("c-sync").await.unwrap();
    let c_done = store.update_task("c-sync", TaskUpdatePatch { status: Some(TaskStatus::Done), expected_version: Some(c_reclaimed.version), ..Default::default() }).await.unwrap();
    assert_eq!(c_done.status, TaskStatus::Done);
    assert_eq!(c_done.kanban_column, "done");
    assert!(store.list_active_leases("ws-sync").await.unwrap().is_empty());
    let agent_after = store.get_agent("agent-sync").await.unwrap();
    assert_eq!(agent_after.status, AgentStatus::Idle);
    assert_eq!(agent_after.current_task_id, None);

    let run_after = store.get_run(&run.id).await.unwrap();
    assert_eq!(run_after.status, RunStatus::Running);
    let p_unlocked = store.get_task("p-sync").await.unwrap();
    assert_eq!(p_unlocked.status, TaskStatus::Ready);
    assert_eq!(p_unlocked.kanban_column, "ready");
}

#[tokio::test]
async fn run_waiting_approval_and_cancellation_cascade_guards() {
    let store = seed_ws("ws-cancel", "/tmp/ws-cancel", &[]).await;
    reg_agent(&store, "ag-1", "ws-cancel").await;
    reg_agent(&store, "ag-2", "ws-cancel").await;

    let mut leaf1 = make_task("leaf-1", "ws-cancel", TaskStatus::Ready, IsolationMode::GitWorktree, &["src/a.rs"]);
    leaf1.approval_policy = ApprovalPolicy::OnComplete;
    let mut leaf2 = make_task("leaf-2", "ws-cancel", TaskStatus::Ready, IsolationMode::GitWorktree, &["src/b.rs"]);
    leaf2.approval_policy = ApprovalPolicy::OnComplete;
    store.create_task(leaf1).await.unwrap();
    store.create_task(leaf2).await.unwrap();

    let tasks = store.list_tasks("ws-cancel", None).await.unwrap();
    let plan = compile_workflow(&tasks, &[], &["leaf-1".to_string(), "leaf-2".to_string()], &CompileOptions { entry_task_ids: vec!["leaf-1".to_string(), "leaf-2".to_string()], include_pinned_context: true }).unwrap();
    let (run, _, _) = store.start_run("ws-cancel", plan, "human_director").await.unwrap();

    // Claim both; handoff leaf-1 into InReview while leaf-2 is still active -> run stays Running
    store.claim_task_atomic("ws-cancel", Some(&run.id), "leaf-1", "ag-1", Some(120)).await.unwrap();
    store.claim_task_atomic("ws-cancel", Some(&run.id), "leaf-2", "ag-2", Some(120)).await.unwrap();
    let h1 = store.submit_task_handoff("ws-cancel", Some(&run.id), "leaf-1", "ag-1", "Done 1", None, true).await.unwrap();
    assert_eq!(h1.task_status, TaskStatus::InReview);
    assert_eq!(store.get_run(&run.id).await.unwrap().status, RunStatus::Running);

    // Duplicate handoff on InReview task must be rejected with Conflict (no duplicate approval)
    let dup_err = store.submit_task_handoff("ws-cancel", Some(&run.id), "leaf-1", "ag-1", "Dup", None, true).await.unwrap_err();
    assert!(matches!(dup_err, lokiro_core::LokiroError::Conflict(_)));

    // Calling release_or_fail_task(fail=true) on an already InReview task must NOT overwrite InReview
    store.release_or_fail_task("ws-cancel", Some(&run.id), "leaf-1", "ag-1", true, "late error").await.unwrap();
    assert_eq!(store.get_task("leaf-1").await.unwrap().status, TaskStatus::InReview);

    // Cancel run while leaf-1 is InReview and leaf-2 is Claimed (with active lease & busy ag-2)
    let cancelled = store.update_run_status(&run.id, RunStatus::Cancelled, "human_director").await.unwrap();
    assert_eq!(cancelled.status, RunStatus::Cancelled);

    // Pending approval expired, leases released, ag-2 idle, steps cancelled, tasks reset to Ready!
    assert_eq!(store.get_approval(h1.approval_id.as_deref().unwrap()).await.unwrap().status, ApprovalStatus::Expired);
    assert!(store.list_active_leases("ws-cancel").await.unwrap().is_empty());
    assert_eq!(store.get_agent("ag-2").await.unwrap().status, AgentStatus::Idle);
    assert_eq!(store.get_agent("ag-2").await.unwrap().current_task_id, None);
    for step in store.list_run_steps(&run.id).await.unwrap() { assert_eq!(step.status, TaskStatus::Cancelled); }
    for tid in ["leaf-1", "leaf-2"] {
        let t = store.get_task(tid).await.unwrap();
        assert_eq!(t.status, TaskStatus::Ready);
        assert_eq!(t.kanban_column, "ready");
        assert_eq!(t.assigned_agent_id, None);
    }

    // Cannot resume a cancelled run or submit handoff into a cancelled run
    let resume_err = store.update_run_status(&run.id, RunStatus::Running, "human_director").await.unwrap_err();
    assert!(matches!(resume_err, lokiro_core::LokiroError::Conflict(_)));

    let late_handoff = store.submit_task_handoff("ws-cancel", Some(&run.id), "leaf-2", "ag-2", "Late", None, false).await.unwrap_err();
    assert!(matches!(late_handoff, lokiro_core::LokiroError::Conflict(_)));
}

#[tokio::test]
async fn cancelled_step_unblocks_parent_and_rejected_approval_clears_assignment() {
    let store = seed_ws("ws-edge", "/tmp/ws-edge", &[]).await;
    reg_agent(&store, "ag-e", "ws-edge").await;

    let mut parent = make_task("p-e", "ws-edge", TaskStatus::Ready, IsolationMode::SharedLock, &["src/p.rs"]);
    parent.approval_policy = ApprovalPolicy::OnComplete;
    let mut c1 = make_task("c1-e", "ws-edge", TaskStatus::Ready, IsolationMode::SharedLock, &["src/c1.rs"]);
    c1.parent_task_id = Some("p-e".to_string());
    c1.approval_policy = ApprovalPolicy::None;
    let mut c2 = make_task("c2-e", "ws-edge", TaskStatus::Ready, IsolationMode::SharedLock, &["src/c2.rs"]);
    c2.parent_task_id = Some("p-e".to_string());
    c2.approval_policy = ApprovalPolicy::None;

    store.create_task(parent).await.unwrap();
    store.create_task(c1).await.unwrap();
    store.create_task(c2).await.unwrap();
    for cid in ["c1-e", "c2-e"] {
        add_edge(&store, format!("e-{cid}"), "ws-edge".to_string(), "p-e".to_string(), cid.to_string(), EdgeKind::HardDependency).await;
    }

    let tasks = store.list_tasks("ws-edge", None).await.unwrap();
    let edges = store.list_edges("ws-edge").await.unwrap();
    let plan = compile_workflow(&tasks, &edges, &["p-e".to_string()], &compile_opts(&["p-e"])).unwrap();
    let (run, _, _) = store.start_run("ws-edge", plan, "human_director").await.unwrap();

    // Handoff c1-e (bottom-up leaf -> InReview with human confirmation), cancel c2-e manually ->
    // leaves are [InReview, Cancelled] so run enters WaitingApproval; approving c1-e then unlocks parent!
    store.claim_task_atomic("ws-edge", Some(&run.id), "c1-e", "ag-e", Some(60)).await.unwrap();
    let h_c1 = store.submit_task_handoff("ws-edge", Some(&run.id), "c1-e", "ag-e", "c1 done", None, false).await.unwrap();
    assert_eq!(h_c1.task_status, TaskStatus::InReview);
    let c1_app_id = h_c1.approval_id.expect("leaf c1-e requires human confirm");

    let c2_cur = store.get_task("c2-e").await.unwrap();
    store.update_task("c2-e", TaskUpdatePatch { status: Some(TaskStatus::Cancelled), expected_version: Some(c2_cur.version), ..Default::default() }).await.unwrap();
    assert_eq!(store.get_run(&run.id).await.unwrap().status, RunStatus::WaitingApproval);

    store.resolve_approval(&c1_app_id, true, "human_director", Some("LGTM")).await.unwrap();

    let run_unlocked = store.get_run(&run.id).await.unwrap();
    assert_eq!(run_unlocked.status, RunStatus::Running);
    assert_eq!(store.get_task("p-e").await.unwrap().status, TaskStatus::Ready);

    // Cancelled prerequisite c2-e must NOT block claiming unlocked parent p-e!
    store.claim_task_atomic("ws-edge", Some(&run.id), "p-e", "ag-e", Some(60)).await.unwrap();
    let hp = store.submit_task_handoff("ws-edge", Some(&run.id), "p-e", "ag-e", "p review", None, true).await.unwrap();
    let app_id = hp.approval_id.expect("approval for p-e");
    assert_eq!(store.get_run(&run.id).await.unwrap().status, RunStatus::WaitingApproval);

    // Reject approval -> task & step become Blocked, assignment cleared, run pauses out of WaitingApproval
    store.resolve_approval(&app_id, false, "human_director", Some("Needs rework")).await.unwrap();
    let p_rejected = store.get_task("p-e").await.unwrap();
    assert_eq!(p_rejected.status, TaskStatus::Blocked);
    assert_eq!(p_rejected.kanban_column, "blocked");
    assert_eq!(p_rejected.assigned_agent_id, None);
    let p_step = store.list_run_steps(&run.id).await.unwrap().into_iter().find(|s| s.task_id == "p-e").unwrap();
    assert_eq!(p_step.status, TaskStatus::Blocked);
    assert_eq!(p_step.agent_id, None);
    assert_eq!(store.get_run(&run.id).await.unwrap().status, RunStatus::Running);
}

#[tokio::test]
async fn orchestrator_durability_tables_and_cancel_recovery_work() {
    use lokiro_core::ApprovalKind;
    use lokiro_store::{ PendingWorktreeMergeRecord, RunDispatchMode, RunRuntimeState, RuntimeJob, RuntimeJobKind, RuntimeJobStatus, SharedSessionRecord };

    let store = Store::in_memory().await.unwrap();
    let table_names: Vec<String> = sqlx::query(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE '_sqlx%' ORDER BY name",
    ).fetch_all(store.pool()).await.unwrap().into_iter().map(|r| r.get("name")).collect();

    for expected in ["run_runtime_state", "runtime_jobs", "pending_worktree_merges", "shared_sessions"] {
        assert!(table_names.contains(&expected.to_string()), "missing durable table {expected}");
    }

    store.create_workspace(make_workspace("ws-dur", "/tmp/dur")).await.unwrap();
    reg_agent(&store, "ag-dur", "ws-dur").await;
    let t_ready = add_task(&store, "t-dur-1", "ws-dur", TaskStatus::Ready, IsolationMode::SharedLock, &["src/a.rs"]).await;
    let t_blocked = add_task(&store, "t-dur-blocked", "ws-dur", TaskStatus::Blocked, IsolationMode::SharedLock, &["src/b.rs"],).await;

    let plan = compile_workflow(
        &[t_ready.clone(), t_blocked.clone()], &[], &[t_ready.id.clone(), t_blocked.id.clone()], &CompileOptions { entry_task_ids: vec![t_ready.id.clone(), t_blocked.id.clone()], include_pinned_context: true },
    ).unwrap();
    let (run, _, _) = store.start_run("ws-dur", plan.clone(), "human_director").await.unwrap();
    let blocked_set = std::collections::HashSet::from([t_blocked.id.clone()]);
    store.replan_run_preserving_progress(&run.id, plan, &blocked_set).await.unwrap();

    // 1. RunRuntimeState CRUD + list_active_runs_all_workspaces
    let now = Utc::now();
    store.upsert_run_runtime_state(RunRuntimeState {
            run_id: run.id.clone(), workspace_id: "ws-dur".to_string(), dispatch_mode: RunDispatchMode::Live, decomposing: true,
            override_provider: Some(AgentProvider::Antigravity), override_model: Some("gemini-3.5-pro".to_string()), override_effort: Some(ReasoningEffort::High), recovery_attempts: 0, last_error: None, updated_at: now,
        }).await.unwrap();
    let rt = store.get_run_runtime_state(&run.id).await.unwrap().unwrap();
    assert_eq!(rt.dispatch_mode, RunDispatchMode::Live);
    assert!(rt.decomposing);
    store.set_run_decomposing(&run.id, false).await.unwrap();
    store.increment_run_recovery_attempts(&run.id, Some("transient")).await.unwrap();
    let rt2 = store.get_run_runtime_state(&run.id).await.unwrap().unwrap();
    assert!(!rt2.decomposing);
    assert_eq!(rt2.recovery_attempts, 1);
    assert_eq!(rt2.last_error.as_deref(), Some("transient"));
    assert_eq!(store.list_active_runs_all_workspaces().await.unwrap().into_iter().filter(|r| r.id == run.id).count(), 1);

    // 2. RuntimeJob CRUD
    let job_dec = store.create_runtime_job(RuntimeJob {
            id: "job-dec-dur".to_string(), workspace_id: "ws-dur".to_string(), run_id: Some(run.id.clone()), task_id: t_blocked.id.clone(), job_kind: RuntimeJobKind::Decompose, status: RuntimeJobStatus::Running, provider: Some(AgentProvider::Antigravity),
            transport: Some(AgentTransport::AntigravityConversation), agent_id: Some("ag-dur".to_string()), conversation_id: None, model: None, effort: None, attempt_count: 1,
            last_error: None, payload_json: json!({ "target_count": 2 }), started_at: now, updated_at: now, finished_at: None,
        }).await.unwrap();
    store.update_runtime_job_conversation(&job_dec.id, "conv-123", Some("gemini-3.5-pro")).await.unwrap();
    assert!(store.has_active_runtime_job_for_task(&t_blocked.id, RuntimeJobKind::Decompose) .await.unwrap());
    assert!(store.get_active_decomposing_task_ids(&run.id) .await.unwrap().contains(&t_blocked.id));
    assert_eq!(store.count_runtime_jobs_for_task(Some(&run.id), &t_blocked.id, RuntimeJobKind::Decompose).await.unwrap(), 1);
    store.finish_runtime_job(&job_dec.id, RuntimeJobStatus::Completed, None).await.unwrap();
    assert!(!store.has_active_runtime_job_for_task(&t_blocked.id, RuntimeJobKind::Decompose) .await.unwrap());

    // 3. PendingWorktreeMerge & SharedSession CRUD
    store.upsert_pending_worktree_merge(PendingWorktreeMergeRecord {
            run_id: run.id.clone(), task_id: t_ready.id.clone(), repo_root: "/tmp/dur".to_string(), worktree_path: "/tmp/dur-wt".to_string(), branch: "task/dur".to_string(), target_branch: "main".to_string(), created_at: now,
        }).await.unwrap();
    assert!(store.take_pending_worktree_merge(&run.id, &t_ready.id) .await.unwrap().is_some());
    assert!(store.take_pending_worktree_merge(&run.id, &t_ready.id) .await.unwrap().is_none());
    store.upsert_pending_worktree_merge(PendingWorktreeMergeRecord {
            run_id: run.id.clone(), task_id: t_blocked.id.clone(), repo_root: "/tmp/dur".to_string(), worktree_path: "/tmp/dur-wt2".to_string(), branch: "task/dur2".to_string(), target_branch: "main".to_string(), created_at: now,
        }).await.unwrap();
    assert_eq!(store.take_all_pending_worktree_merges_for_run(&run.id) .await.unwrap().len(), 1);

    store.upsert_shared_session(SharedSessionRecord {
            scope_key: run.id.clone(), parent_task_id: t_blocked.id.clone(), conversation_id: "conv-shared-1".to_string(), provider: AgentProvider::Antigravity,
            transport: AgentTransport::AntigravityConversation, model: Some("gemini-3.5-flash".to_string()), turns_json: json!([{ "role": "user", "text": "hello" }]), updated_at: now,
        }).await.unwrap();
    assert!(store.has_shared_session(&run.id, &t_blocked.id) .await.unwrap());
    assert_eq!(store.get_shared_session(&run.id, &t_blocked.id).await.unwrap().unwrap().conversation_id, "conv-shared-1");

    // 4. reset_interrupted_step_to_ready & expire_orphaned_command_approvals
    store.claim_task_atomic("ws-dur", Some(&run.id), &t_ready.id, "ag-dur", Some(120)).await.unwrap();
    assert!(store.reset_interrupted_step_to_ready("ws-dur", &run.id, &t_ready.id, "server restarted").await.unwrap());
    assert_eq!(store.get_task(&t_ready.id).await.unwrap().status, TaskStatus::Ready);
    let cmd_app = add_approval(&store, "app-cmd-1", "ws-dur", Some(&run.id), Some(&t_ready.id), Some("ag-dur"), ApprovalKind::CommandExecution, "Run cargo test").await;
    let complete_app = add_approval(&store, "app-done-1", "ws-dur", Some(&run.id), Some(&t_ready.id), Some("ag-dur"), ApprovalKind::TaskCompletion, "Verify complete").await;
    let expired = store.expire_orphaned_command_approvals(&run.id, "restarted").await.unwrap();
    assert_eq!(expired, 1);
    assert_eq!(store.get_approval(&cmd_app.id).await.unwrap().status, ApprovalStatus::Expired);
    assert_eq!(store.get_approval(&complete_app.id).await.unwrap().status, ApprovalStatus::Pending);

    // 5. Cancelling run releases blocked tasks back to ready and cancels active runtime_jobs
    store.set_run_decomposing(&run.id, true).await.unwrap();
    store.create_runtime_job(RuntimeJob {
            id: "job-cancel-1".to_string(), workspace_id: "ws-dur".to_string(), run_id: Some(run.id.clone()), task_id: t_ready.id.clone(), job_kind: RuntimeJobKind::Step,
            status: RuntimeJobStatus::Running, provider: Some(AgentProvider::Claude), transport: Some(AgentTransport::McpStreamableHttp), agent_id: Some("ag-dur".to_string()),
            conversation_id: None, model: None, effort: None, attempt_count: 1, last_error: None, payload_json: json!({}), started_at: now, updated_at: now, finished_at: None,
        }).await.unwrap();
    store.update_run_status(&run.id, RunStatus::Cancelled, "human_director").await.unwrap();
    assert_eq!(store.get_task(&t_blocked.id).await.unwrap().status, TaskStatus::Ready);
    assert!(store.list_active_runtime_jobs(Some(&run.id)) .await.unwrap().is_empty());
    assert!(!store.get_run_runtime_state(&run.id) .await.unwrap().unwrap() .decomposing);
}

#[tokio::test]
async fn multi_task_waiting_approval_unblocks_and_failed_run_cleans_up_siblings_and_guards() {
    use lokiro_store::{ RunDispatchMode, RunRuntimeState, RuntimeJob, RuntimeJobKind, RuntimeJobStatus };

    let store = seed_ws("ws-multi-wa", "/tmp/multi-wa", &[]).await;
    reg_agent(&store, "ag-a", "ws-multi-wa").await;
    reg_agent(&store, "ag-b", "ws-multi-wa").await;

    let mut t1 = make_task("t1", "ws-multi-wa", TaskStatus::Ready, IsolationMode::SharedLock, &["src/t1.rs"]);
    t1.approval_policy = ApprovalPolicy::OnComplete;
    let mut t2 = make_task("t2", "ws-multi-wa", TaskStatus::Ready, IsolationMode::SharedLock, &["src/t2.rs"]);
    t2.approval_policy = ApprovalPolicy::OnComplete;
    store.create_task(t1).await.unwrap();
    store.create_task(t2).await.unwrap();

    let tasks = store.list_tasks("ws-multi-wa", None).await.unwrap();
    let plan = compile_workflow(&tasks, &[], &["t1".to_string(), "t2".to_string()], &CompileOptions { entry_task_ids: vec!["t1".to_string(), "t2".to_string()], include_pinned_context: true }).unwrap();
    let (run, _, _) = store.start_run("ws-multi-wa", plan, "human_director").await.unwrap();

    // Claim & handoff both tasks into InReview -> run enters WaitingApproval
    store.claim_task_atomic("ws-multi-wa", Some(&run.id), "t1", "ag-a", Some(120)).await.unwrap();
    store.claim_task_atomic("ws-multi-wa", Some(&run.id), "t2", "ag-b", Some(120)).await.unwrap();

    // Ownership guard: ag-b cannot handoff or release/fail ag-a's claimed task t1
    let hijack_err = store.submit_task_handoff("ws-multi-wa", Some(&run.id), "t1", "ag-b", "Hijack", None, false).await.unwrap_err();
    assert!(matches!(hijack_err, lokiro_core::LokiroError::Conflict(_)));
    store.release_or_fail_task("ws-multi-wa", Some(&run.id), "t1", "ag-b", true, "stale fail").await.unwrap();
    assert_eq!(store.get_task("t1").await.unwrap().status, TaskStatus::Claimed);
    assert_eq!(store.get_task("t1").await.unwrap().assigned_agent_id.as_deref(), Some("ag-a"));

    let h1 = store.submit_task_handoff("ws-multi-wa", Some(&run.id), "t1", "ag-a", "Done t1", None, true).await.unwrap();
    let _h2 = store.submit_task_handoff("ws-multi-wa", Some(&run.id), "t2", "ag-b", "Done t2", None, true).await.unwrap();
    assert_eq!(store.get_run(&run.id).await.unwrap().status, RunStatus::WaitingApproval);

    // release_or_fail_task(fail=false) on an InReview task must NOT revert it to Ready!
    store.release_or_fail_task("ws-multi-wa", Some(&run.id), "t1", "ag-a", false, "late pause release").await.unwrap();
    assert_eq!(store.get_task("t1").await.unwrap().status, TaskStatus::InReview);

    // Manually move t1 from InReview -> Ready while t2 is STILL InReview ->
    // run MUST exit WaitingApproval back to Running so t1 can be claimed!
    let t1_cur = store.get_task("t1").await.unwrap();
    store.update_task("t1", TaskUpdatePatch { status: Some(TaskStatus::Ready), expected_version: Some(t1_cur.version), ..Default::default() }).await.unwrap();
    assert_eq!(store.get_run(&run.id).await.unwrap().status, RunStatus::Running);
    assert_eq!(store.get_approval(h1.approval_id.as_deref().unwrap()).await.unwrap().status, ApprovalStatus::Expired);

    // Re-claim t1 (succeeds because run is Running!), pause run, then handoff t1 without run_id ->
    // paused run's run_step still stays in sync!
    store.claim_task_atomic("ws-multi-wa", Some(&run.id), "t1", "ag-a", Some(120)).await.unwrap();
    store.update_run_status(&run.id, RunStatus::Paused, "human_director").await.unwrap();
    let h1_paused = store.submit_task_handoff("ws-multi-wa", None, "t1", "ag-a", "Done while paused", None, true).await.unwrap();
    assert_eq!(h1_paused.task_status, TaskStatus::InReview);
    let step_t1 = store.list_run_steps(&run.id).await.unwrap().into_iter().find(|s| s.task_id == "t1").unwrap();
    assert_eq!(step_t1.status, TaskStatus::InReview);

    // continue_approval_with_supplement while run is Paused MUST keep run Paused!
    store.continue_approval_with_supplement(h1_paused.approval_id.as_deref().unwrap(), "human_director", "Add tests").await.unwrap();
    assert_eq!(store.get_run(&run.id).await.unwrap().status, RunStatus::Paused);
    assert_eq!(store.get_task("t1").await.unwrap().status, TaskStatus::Ready);

    // Resume run, claim t1, create durable runtime job + decomposing=true, then fail t1 ->
    // failing the run MUST clean up sibling t2 (InReview + pending approval), leases, agents, and runtime_jobs!
    store.update_run_status(&run.id, RunStatus::Running, "human_director").await.unwrap();
    let now = Utc::now();
    store.upsert_run_runtime_state(RunRuntimeState {
            run_id: run.id.clone(), workspace_id: "ws-multi-wa".to_string(), dispatch_mode: RunDispatchMode::Live, decomposing: true, override_provider: None,
            override_model: None, override_effort: None, recovery_attempts: 0, last_error: None, updated_at: now,
        }).await.unwrap();
    store.create_runtime_job(RuntimeJob {
            id: "job-t1-fail".to_string(), workspace_id: "ws-multi-wa".to_string(), run_id: Some(run.id.clone()), task_id: "t1".to_string(), job_kind: RuntimeJobKind::Step,
            status: RuntimeJobStatus::Running, provider: Some(AgentProvider::Mock), transport: Some(AgentTransport::InProcess), agent_id: Some("ag-a".to_string()),
            conversation_id: None, model: None, effort: None, attempt_count: 1, last_error: None, payload_json: json!({}), started_at: now, updated_at: now, finished_at: None,
        }).await.unwrap();
    store.claim_task_atomic("ws-multi-wa", Some(&run.id), "t1", "ag-a", Some(120)).await.unwrap();
    store.release_or_fail_task("ws-multi-wa", Some(&run.id), "t1", "ag-a", true, "boom").await.unwrap();

    assert_eq!(store.get_run(&run.id).await.unwrap().status, RunStatus::Failed);
    // Sibling t2 was InReview with pending approval -> approval expired, step cancelled, task released to Ready!
    assert_eq!(store.get_task("t2").await.unwrap().status, TaskStatus::Ready);
    assert!(store.list_approvals("ws-multi-wa", Some(ApprovalStatus::Pending)) .await.unwrap().is_empty());
    assert!(store.list_active_leases("ws-multi-wa").await.unwrap().is_empty());
    assert!(store.list_active_runtime_jobs(Some(&run.id)) .await.unwrap().is_empty());
    assert!(!store.get_run_runtime_state(&run.id) .await.unwrap().unwrap() .decomposing);
}

#[tokio::test]
async fn delete_task_frees_agent_expires_approvals_and_advances_active_run() {
    let store = seed_ws("ws-del-sync", "/tmp/del-sync", &[]).await;
    reg_agent(&store, "ag-del", "ws-del-sync").await;

    let mut parent = make_task("p-del", "ws-del-sync", TaskStatus::Ready, IsolationMode::SharedLock, &["src/p.rs"]);
    parent.approval_policy = ApprovalPolicy::None;
    let mut child = make_task("c-del", "ws-del-sync", TaskStatus::Ready, IsolationMode::SharedLock, &["src/c.rs"]);
    child.parent_task_id = Some("p-del".to_string());
    child.approval_policy = ApprovalPolicy::OnComplete;
    store.create_task(parent).await.unwrap();
    store.create_task(child).await.unwrap();
    add_edge(&store, "edge-del".to_string(), "ws-del-sync".to_string(), "p-del".to_string(), "c-del".to_string(), EdgeKind::HardDependency).await;

    let tasks = store.list_tasks("ws-del-sync", None).await.unwrap();
    let edges = store.list_edges("ws-del-sync").await.unwrap();
    let plan = compile_workflow(&tasks, &edges, &["p-del".to_string()], &compile_opts(&["p-del"])).unwrap();
    let (run, _, _) = store.start_run("ws-del-sync", plan, "human_director").await.unwrap();

    // Claim child (busy agent + active lease) and create a pending command approval for it
    store.claim_task_atomic("ws-del-sync", Some(&run.id), "c-del", "ag-del", Some(120)).await.unwrap();
    let app = add_approval(&store, "app-del-1", "ws-del-sync", Some(&run.id), Some("c-del"), Some("ag-del"), lokiro_core::ApprovalKind::CommandExecution, "Run command").await;

    // Delete child while it is running -> agent must become Idle, approval Expired, run advances & unlocks p-del!
    store.delete_task("c-del").await.unwrap();

    let agent = store.get_agent("ag-del").await.unwrap();
    assert_eq!(agent.status, AgentStatus::Idle);
    assert_eq!(agent.current_task_id, None);
    assert_eq!(store.get_approval(&app.id).await.unwrap().status, ApprovalStatus::Expired);
    assert!(store.list_active_leases("ws-del-sync").await.unwrap().is_empty());

    let run_after = store.get_run(&run.id).await.unwrap();
    assert_eq!(run_after.status, RunStatus::Running);
    assert_eq!(store.get_task("p-del").await.unwrap().status, TaskStatus::Ready);
}

#[tokio::test]
async fn delete_task_emits_task_updated_for_unlocked_standalone_parent() {
    let store = seed_ws("ws-del-parent-ev", "/tmp/del-parent-ev", &[]).await;

    let parent = make_task("p-blocked", "ws-del-parent-ev", TaskStatus::Blocked, IsolationMode::SharedLock, &["src/p.rs"]);
    let mut child = make_task("c-prereq", "ws-del-parent-ev", TaskStatus::Ready, IsolationMode::SharedLock, &["src/c.rs"]);
    child.parent_task_id = Some("p-blocked".to_string());
    store.create_task(parent).await.unwrap();
    store.create_task(child).await.unwrap();
    add_edge(&store, "edge-p-c".to_string(), "ws-del-parent-ev".to_string(), "p-blocked".to_string(), "c-prereq".to_string(), EdgeKind::HardDependency).await;

    let mut rx = store.subscribe_audit();
    store.delete_task("c-prereq").await.unwrap();

    assert_eq!(store.get_task("p-blocked").await.unwrap().status, TaskStatus::Ready);

    let timeline = store.list_timeline("ws-del-parent-ev", None, Some(0), None, Some(50)).await.unwrap();
    let unlocked_ev = timeline.iter().find(|e| e.event_type == "task.updated" && e.task_id.as_deref() == Some("p-blocked")).expect("delete_task must emit task.updated for unlocked standalone parent");
    assert_eq!(unlocked_ev.payload["status"], "ready");
    assert_eq!(unlocked_ev.payload["previous_status"], "blocked");
    assert_eq!(unlocked_ev.payload["deleted_task_id"], "c-prereq");

    // Verify broadcast subscriber also received both task.deleted and task.updated.
    let mut seen_types = Vec::new();
    while let Ok(ev) = rx.try_recv() { seen_types.push((ev.event_type, ev.task_id)); }
    assert!(seen_types.contains(&("task.deleted".to_string(), Some("c-prereq".to_string()))));
    assert!(seen_types.contains(&("task.updated".to_string(), Some("p-blocked".to_string()))));
}

#[tokio::test]
async fn cleanup_terminated_run_expires_null_run_id_task_approvals_but_preserves_context_patch() {
    let store = seed_ws("ws-null-app", "/tmp/null-app", &[]).await;
    reg_agent(&store, "ag-1", "ws-null-app").await;
    reg_agent(&store, "ag-2", "ws-null-app").await;

    let mut t1 = make_task("t1", "ws-null-app", TaskStatus::Ready, IsolationMode::SharedLock, &["src/a.rs"]);
    t1.approval_policy = ApprovalPolicy::None;
    let mut t2 = make_task("t2", "ws-null-app", TaskStatus::Ready, IsolationMode::SharedLock, &["src/b.rs"]);
    t2.approval_policy = ApprovalPolicy::OnComplete;
    store.create_task(t1).await.unwrap();
    store.create_task(t2).await.unwrap();

    let tasks = store.list_tasks("ws-null-app", None).await.unwrap();
    let plan = compile_workflow(&tasks, &[], &["t1".to_string(), "t2".to_string()], &CompileOptions { entry_task_ids: vec!["t1".to_string(), "t2".to_string()], include_pinned_context: true }).unwrap();
    let (run, _, _) = store.start_run("ws-null-app", plan, "human_director").await.unwrap();

    store.claim_task_atomic("ws-null-app", Some(&run.id), "t1", "ag-1", Some(120)).await.unwrap();
    store.claim_task_atomic("ws-null-app", Some(&run.id), "t2", "ag-2", Some(120)).await.unwrap();

    // Create a task-scoped CommandExecution approval with run_id = None (e.g. MCP human_request_approval)
    let task_scoped_app = add_approval(&store, "app-null-run-cmd", "ws-null-app", None, Some("t2"), Some("ag-2"), lokiro_core::ApprovalKind::CommandExecution, "Run deploy script").await;

    // Create a workspace ContextPatch approval linked to t2 with run_id = None (must NOT be expired)
    let ctx_patch_app = add_approval(&store, "app-null-run-ctx", "ws-null-app", None, Some("t2"), Some("ag-2"), lokiro_core::ApprovalKind::ContextPatch, "Patch architecture doc").await;

    // Failing t1 fails the run and triggers cleanup_terminated_run_tx for sibling t2.
    store.release_or_fail_task("ws-null-app", Some(&run.id), "t1", "ag-1", true, "worker crashed").await.unwrap();

    assert_eq!(store.get_run(&run.id).await.unwrap().status, RunStatus::Failed);
    assert_eq!(store.get_task("t2").await.unwrap().status, TaskStatus::Ready);
    assert_eq!(store.get_approval(&task_scoped_app.id).await.unwrap().status, ApprovalStatus::Expired, "task-scoped approval with run_id = None must be expired when run terminates");
    assert_eq!(store.get_approval(&ctx_patch_app.id).await.unwrap().status, ApprovalStatus::Pending, "context_patch approval must remain pending to stay in sync with context_patch_proposals");
}

#[tokio::test]
async fn list_latest_timeline_returns_tail_window_in_ascending_order() {
    let store = seed_ws("ws-latest-tl", "/tmp/latest-tl", &[]).await;

    let mut last_seq = 0i64;
    for i in 1..=350 {
        let ev = store.append_audit_event("ws-latest-tl", None, None, None, "task.progress", "agent:bot", json!({ "index": i })).await.unwrap();
        last_seq = ev.seq;
    }

    let latest = store.list_latest_timeline("ws-latest-tl", None, Some(0), None, Some(50)).await.unwrap();
    assert_eq!(latest.len(), 50);
    assert_eq!(latest.last().unwrap().seq, last_seq);
    assert_eq!(latest.first().unwrap().payload["index"], 301);
    assert_eq!(latest.last().unwrap().payload["index"], 350);
    for pair in latest.windows(2) { assert!(pair[0].seq < pair[1].seq, "latest timeline must be sorted seq ASC"); }
}

#[tokio::test]
async fn update_task_and_handoff_emit_task_updated_for_unlocked_standalone_parent() {
    let store = seed_ws("ws-unlock-ev", "/tmp/unlock-ev", &[]).await;

    let parent1 = make_task("p-upd", "ws-unlock-ev", TaskStatus::Blocked, IsolationMode::SharedLock, &["src/**"]);
    let child1 = make_task("c-upd", "ws-unlock-ev", TaskStatus::Ready, IsolationMode::SharedLock, &["src/a.rs"]);
    store.create_task(parent1).await.unwrap();
    store.create_task(child1.clone()).await.unwrap();
    add_edge(&store, "edge-upd".to_string(), "ws-unlock-ev".to_string(), "p-upd".to_string(), "c-upd".to_string(), EdgeKind::HardDependency).await;

    // 1. Completing c-upd via update_task unlocks p-upd AND emits task.updated for p-upd.
    store.update_task("c-upd", TaskUpdatePatch { status: Some(TaskStatus::Done), expected_version: Some(child1.version), ..Default::default() }).await.unwrap();

    assert_eq!(store.get_task("p-upd").await.unwrap().status, TaskStatus::Ready);
    let tl1 = store.list_timeline("ws-unlock-ev", None, Some(0), Some("task.updated"), Some(50)).await.unwrap();
    let p1_ev = tl1.iter().find(|ev| ev.task_id.as_deref() == Some("p-upd")).expect("expected task.updated audit event for standalone parent unlocked by update_task");
    assert_eq!(p1_ev.payload["status"], "ready");
    assert_eq!(p1_ev.payload["previous_status"], "blocked");
    assert_eq!(p1_ev.payload["completed_task_id"], "c-upd");

    // 2. Completing c-ho via standalone submit_task_handoff unlocks p-ho AND emits task.updated.
    let parent2 = make_task("p-ho", "ws-unlock-ev", TaskStatus::Blocked, IsolationMode::SharedLock, &["src/**"]);
    let mut child2 = make_task("c-ho", "ws-unlock-ev", TaskStatus::Ready, IsolationMode::SharedLock, &["src/b.rs"]);
    child2.approval_policy = ApprovalPolicy::None;
    store.create_task(parent2).await.unwrap();
    store.create_task(child2).await.unwrap();
    add_edge(&store, "edge-ho".to_string(), "ws-unlock-ev".to_string(), "p-ho".to_string(), "c-ho".to_string(), EdgeKind::HardDependency).await;
    store.register_agent(AgentInfo {
            id: "ag-ho".to_string(), workspace_id: "ws-unlock-ev".to_string(), name: "ag-ho".to_string(), provider: AgentProvider::Mock, transport: AgentTransport::InProcess,
            status: AgentStatus::Idle, capabilities: vec!["code".to_string()], current_task_id: None, last_heartbeat_at: Utc::now(), metadata: json!({}), registered_at: Utc::now(),
        }).await.unwrap();
    store.claim_task_atomic("ws-unlock-ev", None, "c-ho", "ag-ho", Some(120)).await.unwrap();
    store.submit_task_handoff("ws-unlock-ev", None, "c-ho", "ag-ho", "finished", None, false).await.unwrap();

    assert_eq!(store.get_task("p-ho").await.unwrap().status, TaskStatus::Ready);
    let tl2 = store.list_timeline("ws-unlock-ev", None, Some(0), Some("task.updated"), Some(50)).await.unwrap();
    let p2_ev = tl2.iter().find(|ev| ev.task_id.as_deref() == Some("p-ho")).expect("expected task.updated audit event for standalone parent unlocked by handoff");
    assert_eq!(p2_ev.payload["status"], "ready");
    assert_eq!(p2_ev.payload["previous_status"], "blocked");
    assert_eq!(p2_ev.payload["completed_task_id"], "c-ho");
}

#[tokio::test]
async fn create_subtask_enforces_git_worktree_and_conflict_records_crud() {
    use lokiro_store::{WorktreeConflictStatus, WorktreeMergeConflictRecord};

    let store = seed_ws("ws-wt-enf", "/tmp/wt-enf", &[]).await;

    // Even when parent is SharedLock, agent subtasks and default None subtasks enforce GitWorktree.
    let parent = make_task("p-shared", "ws-wt-enf", TaskStatus::Ready, IsolationMode::SharedLock, &["src/**"]);
    store.create_task(parent).await.unwrap();

    let agent_sub_coerced = store.create_subtask(CreateSubtaskInput {
            workspace_id: "ws-wt-enf".to_string(), parent_task_id: "p-shared".to_string(), title: "Agent Subtask".to_string(),
            description: "Should use git_worktree".to_string(), created_by_type: TaskAuthorType::Agent, created_by_id: "planner".to_string(), priority: None,
            isolation_mode: Some(IsolationMode::SharedLock), approval_policy: None, write_scope: vec!["src/a.rs".to_string()], read_scope: vec![], preferred_provider: None, edge_kind: None, metadata: None,
        }).await.unwrap();
    assert_eq!(agent_sub_coerced.task.isolation_mode, IsolationMode::GitWorktree);

    let default_sub = store.create_subtask(CreateSubtaskInput {
            workspace_id: "ws-wt-enf".to_string(), parent_task_id: "p-shared".to_string(), title: "Default Subtask".to_string(),
            description: "None defaults to git_worktree".to_string(), created_by_type: TaskAuthorType::Human, created_by_id: "human_director".to_string(), priority: None,
            isolation_mode: None, approval_policy: None, write_scope: vec!["src/b.rs".to_string()], read_scope: vec![], preferred_provider: None, edge_kind: None, metadata: None,
        }).await.unwrap();
    assert_eq!(default_sub.task.isolation_mode, IsolationMode::GitWorktree);

    let ro_sub = store.create_subtask(CreateSubtaskInput {
            workspace_id: "ws-wt-enf".to_string(), parent_task_id: "p-shared".to_string(), title: "ReadOnly Subtask".to_string(),
            description: "Preserves read_only".to_string(), created_by_type: TaskAuthorType::Agent, created_by_id: "planner".to_string(), priority: None,
            isolation_mode: Some(IsolationMode::ReadOnly), approval_policy: None, write_scope: vec![], read_scope: vec!["src/**".to_string()], preferred_provider: None, edge_kind: None, metadata: None,
        }).await.unwrap();
    assert_eq!(ro_sub.task.isolation_mode, IsolationMode::ReadOnly);

    // WorktreeMergeConflictRecord CRUD + ensure_conflict_channel
    let tasks = store.list_tasks("ws-wt-enf", None).await.unwrap();
    let edges = store.list_edges("ws-wt-enf").await.unwrap();
    let plan = compile_workflow(&tasks, &edges, &["p-shared".to_string()], &compile_opts(&["p-shared"])).unwrap();
    let (run, _, _) = store.start_run("ws-wt-enf", plan, "human_director").await.unwrap();

    let ch = store.ensure_conflict_channel("ws-wt-enf", &run.id, "conflict:a+b", "Resolve conflict", vec![agent_sub_coerced.task.id.clone(), default_sub.task.id.clone()], 40).await.unwrap();
    let ch_again = store.ensure_conflict_channel("ws-wt-enf", &run.id, "conflict:a+b", "Resolve conflict", vec![agent_sub_coerced.task.id.clone(), default_sub.task.id.clone()], 40).await.unwrap();
    assert_eq!(ch.id, ch_again.id);

    let now = Utc::now();
    let rec = store.upsert_worktree_merge_conflict(WorktreeMergeConflictRecord {
            id: "conf-1".to_string(), workspace_id: "ws-wt-enf".to_string(), run_id: run.id.clone(), incoming_task_id: default_sub.task.id.clone(),
            incoming_agent_id: Some("ag-b".to_string()), counterparty_task_id: Some(agent_sub_coerced.task.id.clone()), counterparty_agent_id: Some("ag-a".to_string()),
            branch: "lokiro/run/b".to_string(), target_branch: "main".to_string(), worktree_path: "/tmp/wt-enf/.lokiro/worktrees/run/b".to_string(),
            conflicted_files: vec!["src/shared.rs".to_string()], conflict_channel_id: Some(ch.id.clone()), status: WorktreeConflictStatus::Resolving, rounds_attempted: 0,
            resolved_merge_sha: None, resolution_summary: None, last_error: None, created_at: now, updated_at: now, resolved_at: None,
        }).await.unwrap();
    assert_eq!(rec.status, WorktreeConflictStatus::Resolving);

    let updated = store.update_worktree_merge_conflict_status("conf-1", WorktreeConflictStatus::Resolved, Some(1), Some("deadbeef1234"), Some("Both agents agreed on merge"), None).await.unwrap();
    assert_eq!(updated.status, WorktreeConflictStatus::Resolved);
    assert_eq!(updated.rounds_attempted, 1);
    assert_eq!(updated.resolved_merge_sha.as_deref(), Some("deadbeef1234"));
    assert!(updated.resolved_at.is_some());

    let listed = store.list_worktree_merge_conflicts("ws-wt-enf", Some(&run.id)).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].conflicted_files, vec!["src/shared.rs".to_string()]);
}

#[tokio::test]
async fn migration_0008_conflict_indexes_and_explain_query_plan() {
    let store = Store::in_memory().await.unwrap();

    // Verify all 4 composite indexes from 0008_conflict_query_indexes.sql exist.
    let index_names: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'index' AND name IN (
            'idx_audit_ws_event_seq', 'idx_audit_run_task_seq', 'idx_worktree_conflicts_run_task_status',
            'idx_messages_channel_created_desc'
        ) ORDER BY name",
    ).fetch_all(store.pool()).await.unwrap();
    assert_eq!(index_names, vec!["idx_audit_run_task_seq", "idx_audit_ws_event_seq", "idx_messages_channel_created_desc", "idx_worktree_conflicts_run_task_status"]);

    let explain = |sql: &str| {
        let pool = store.pool().clone();
        let query = format!("EXPLAIN QUERY PLAN {sql}");
        async move {
            let rows = sqlx::query(&query).fetch_all(&pool).await.unwrap();
            rows.iter().map(|r| r.get::<String, _>("detail")).collect::<Vec<_>>().join(" | ")
        }
    };

    let plan_ws_event = explain("SELECT * FROM audit_events WHERE workspace_id = 'ws-1' AND event_type = 'worktree.merged' AND seq > 0 ORDER BY seq DESC LIMIT 32").await;
    assert!(plan_ws_event.contains("idx_audit_ws_event_seq"), "expected idx_audit_ws_event_seq in plan: {plan_ws_event}");
    assert!(!plan_ws_event.contains("TEMP B-TREE"), "unexpected temp B-tree in plan: {plan_ws_event}");

    let plan_run_task = explain("SELECT agent_id FROM audit_events WHERE run_id = 'run-1' AND task_id = 't-1' AND workspace_id = 'ws-1' AND agent_id IS NOT NULL AND TRIM(agent_id) != '' ORDER BY seq DESC LIMIT 1").await;
    assert!(plan_run_task.contains("idx_audit_run_task_seq"), "expected idx_audit_run_task_seq in plan: {plan_run_task}");
    assert!(!plan_run_task.contains("TEMP B-TREE"), "unexpected temp B-tree in plan: {plan_run_task}");

    let plan_active_conflict = explain("SELECT * FROM worktree_merge_conflicts WHERE run_id = 'run-1' AND incoming_task_id = 't-1' AND status IN ('resolving', 'escalated', 'failed') ORDER BY +created_at DESC LIMIT 1").await;
    assert!(plan_active_conflict.contains("idx_worktree_conflicts_run_task_status"), "expected idx_worktree_conflicts_run_task_status in plan: {plan_active_conflict}");

    let plan_recent_msgs = explain("SELECT * FROM discussion_messages WHERE channel_id = 'ch-1' ORDER BY created_at DESC LIMIT 20").await;
    assert!(plan_recent_msgs.contains("idx_messages_channel_created_desc"), "expected idx_messages_channel_created_desc in plan: {plan_recent_msgs}");
    assert!(!plan_recent_msgs.contains("TEMP B-TREE"), "unexpected temp B-tree in plan: {plan_recent_msgs}");
}

#[tokio::test]
async fn worktree_conflict_single_update_utf8_truncation_and_list_limit() {
    use chrono::Duration as ChronoDuration;
    use lokiro_store::{WorktreeConflictStatus, WorktreeMergeConflictRecord};

    let store = seed_ws("ws-copt", "/tmp/ws-copt", &[]).await;
    let task = add_task(&store, "t-inc", "ws-copt", TaskStatus::Ready, IsolationMode::GitWorktree, &["src/**"]).await;
    let plan = compile_workflow(std::slice::from_ref(&task), &[], std::slice::from_ref(&task.id), &CompileOptions { entry_task_ids: vec![task.id.clone()], include_pinned_context: true }).unwrap();
    let (run, _, _) = store.start_run("ws-copt", plan, "human_director").await.unwrap();

    // Updating a missing conflict must return NotFound.
    let missing = store.update_worktree_merge_conflict_status("missing-conflict", WorktreeConflictStatus::Failed, None, None, None, Some("boom")).await;
    assert!(matches!(missing, Err(LokiroError::NotFound(_))));

    // Upsert with oversized multi-byte UTF-8 summary (> 8 KiB) and error (> 4 KiB).
    let long_summary = "解决冲突摘要-UTF8边界验证-".repeat(600);
    let long_error = "合并错误详情-UTF8边界验证-".repeat(400);
    assert!(long_summary.len() > 8 * 1024);
    assert!(long_error.len() > 4 * 1024);

    let now = Utc::now();
    let inserted = store.upsert_worktree_merge_conflict(WorktreeMergeConflictRecord {
            id: "conf-trunc".to_string(), workspace_id: "ws-copt".to_string(), run_id: run.id.clone(), incoming_task_id: task.id.clone(),
            incoming_agent_id: Some("ag-1".to_string()), counterparty_task_id: None, counterparty_agent_id: None, branch: "lokiro/run/inc".to_string(),
            target_branch: "main".to_string(), worktree_path: "/tmp/wt/inc".to_string(), conflicted_files: vec!["src/lib.rs".to_string()], conflict_channel_id: None,
            status: WorktreeConflictStatus::Resolving, rounds_attempted: 1, resolved_merge_sha: None, resolution_summary: Some(long_summary.clone()), last_error: Some(long_error.clone()), created_at: now, updated_at: now, resolved_at: None,
        }).await.unwrap();
    let inserted_summary = inserted.resolution_summary.as_deref().unwrap();
    let inserted_error = inserted.last_error.as_deref().unwrap();
    assert!(inserted_summary.len() <= 8 * 1024);
    assert!(inserted_summary.ends_with("... [truncated]"));
    assert!(inserted_error.len() <= 4 * 1024);
    assert!(inserted_error.ends_with("... [truncated]"));

    // Partial update preserves untouched columns (rounds_attempted, summary, last_error, resolved_at).
    let escalated = store.update_worktree_merge_conflict_status("conf-trunc", WorktreeConflictStatus::Escalated, None, None, None, None).await.unwrap();
    assert_eq!(escalated.status, WorktreeConflictStatus::Escalated);
    assert_eq!(escalated.rounds_attempted, 1);
    assert_eq!(escalated.resolution_summary.as_deref(), Some(inserted_summary));
    assert_eq!(escalated.last_error.as_deref(), Some(inserted_error));
    assert!(escalated.resolved_at.is_none());

    // Update with oversized error truncates safely.
    let failed = store.update_worktree_merge_conflict_status("conf-trunc", WorktreeConflictStatus::Failed, Some(2), None, None, Some(&long_error)).await.unwrap();
    assert_eq!(failed.rounds_attempted, 2);
    assert!(failed.last_error.as_deref().unwrap().len() <= 4 * 1024);
    assert!(failed.last_error.as_deref().unwrap().ends_with("... [truncated]"));

    // Transitioning to Resolved with last_error=None clears last_error and populates resolved_at.
    let resolved = store.update_worktree_merge_conflict_status("conf-trunc", WorktreeConflictStatus::Resolved, Some(3), Some("abc123def"), Some(&long_summary), None).await.unwrap();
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
        store.upsert_worktree_merge_conflict(WorktreeMergeConflictRecord {
                id: format!("conf-bulk-{i:03}"), workspace_id: "ws-copt".to_string(), run_id: run.id.clone(), incoming_task_id: task.id.clone(), incoming_agent_id: None,
                counterparty_task_id: None, counterparty_agent_id: None, branch: format!("lokiro/run/b-{i}"), target_branch: "main".to_string(),
                worktree_path: format!("/tmp/wt/{i}"), conflicted_files: vec![], conflict_channel_id: None, status: WorktreeConflictStatus::Resolved, rounds_attempted: 1,
                resolved_merge_sha: None, resolution_summary: None, last_error: None, created_at: ts, updated_at: ts, resolved_at: Some(ts),
            }).await.unwrap();
    }

    let ws_capped = store.list_worktree_merge_conflicts("ws-copt", None).await.unwrap();
    assert_eq!(ws_capped.len(), 200);
    assert_eq!(ws_capped[0].id, "conf-bulk-203");

    let run_full = store.list_worktree_merge_conflicts("ws-copt", Some(&run.id)).await.unwrap();
    assert_eq!(run_full.len(), 205);
}

#[tokio::test]
async fn targeted_conflict_projection_queries_work() {
    use chrono::Duration as ChronoDuration;
    use lokiro_core::SenderType;
    use lokiro_store::{WorktreeConflictStatus, WorktreeMergeConflictRecord};

    let store = seed_ws("ws-proj", "/tmp/ws-proj", &[]).await;
    let t1 = add_task(&store, "t-p1", "ws-proj", TaskStatus::Ready, IsolationMode::GitWorktree, &["a/**"]).await;
    let t2 = add_task(&store, "t-p2", "ws-proj", TaskStatus::Ready, IsolationMode::GitWorktree, &["b/**"]).await;
    let plan = compile_workflow(&[t1.clone(), t2.clone()], &[], &[t1.id.clone(), t2.id.clone()], &CompileOptions { entry_task_ids: vec![t1.id.clone(), t2.id.clone()], include_pinned_context: true }).unwrap();
    let (run, _, _) = store.start_run("ws-proj", plan, "human_director").await.unwrap();

    // 1. find_active_worktree_merge_conflict ignores Resolved and returns latest unresolved record.
    assert!(store.find_active_worktree_merge_conflict(&run.id, &t1.id) .await.unwrap().is_none());

    let t0 = Utc::now();
    store.upsert_worktree_merge_conflict(WorktreeMergeConflictRecord {
            id: "c-resolved".to_string(), workspace_id: "ws-proj".to_string(), run_id: run.id.clone(), incoming_task_id: t1.id.clone(), incoming_agent_id: None,
            counterparty_task_id: None, counterparty_agent_id: None, branch: "lokiro/r/1".to_string(), target_branch: "main".to_string(), worktree_path: "/tmp/w1".to_string(),
            conflicted_files: vec!["a.rs".to_string()], conflict_channel_id: None, status: WorktreeConflictStatus::Resolved, rounds_attempted: 1,
            resolved_merge_sha: Some("sha1".to_string()), resolution_summary: None, last_error: None, created_at: t0, updated_at: t0, resolved_at: Some(t0),
        }).await.unwrap();
    assert!(store.find_active_worktree_merge_conflict(&run.id, &t1.id) .await.unwrap().is_none());

    store.upsert_worktree_merge_conflict(WorktreeMergeConflictRecord {
            id: "c-older-escalated".to_string(), workspace_id: "ws-proj".to_string(), run_id: run.id.clone(), incoming_task_id: t1.id.clone(), incoming_agent_id: None,
            counterparty_task_id: None, counterparty_agent_id: None, branch: "lokiro/r/1".to_string(), target_branch: "main".to_string(), worktree_path: "/tmp/w1".to_string(),
            conflicted_files: vec!["a.rs".to_string()], conflict_channel_id: None, status: WorktreeConflictStatus::Escalated, rounds_attempted: 1, resolved_merge_sha: None,
            resolution_summary: None, last_error: None, created_at: t0 + ChronoDuration::seconds(1), updated_at: t0 + ChronoDuration::seconds(1), resolved_at: None,
        }).await.unwrap();
    store.upsert_worktree_merge_conflict(WorktreeMergeConflictRecord {
            id: "c-latest-resolving".to_string(), workspace_id: "ws-proj".to_string(), run_id: run.id.clone(), incoming_task_id: t1.id.clone(), incoming_agent_id: None,
            counterparty_task_id: None, counterparty_agent_id: None, branch: "lokiro/r/1".to_string(), target_branch: "main".to_string(), worktree_path: "/tmp/w1".to_string(),
            conflicted_files: vec!["a.rs".to_string()], conflict_channel_id: None, status: WorktreeConflictStatus::Resolving, rounds_attempted: 2, resolved_merge_sha: None,
            resolution_summary: None, last_error: None, created_at: t0 + ChronoDuration::seconds(2), updated_at: t0 + ChronoDuration::seconds(2), resolved_at: None,
        }).await.unwrap();

    let active = store.find_active_worktree_merge_conflict(&run.id, &t1.id).await.unwrap().expect("should find latest unresolved conflict");
    assert_eq!(active.id, "c-latest-resolving");
    assert!(store.find_active_worktree_merge_conflict(&run.id, &t2.id) .await.unwrap().is_none());

    // 2. find_latest_task_agent_id returns the most recent non-empty agent_id for (ws, run, task).
    assert!(store.find_latest_task_agent_id("ws-proj", &run.id, &t1.id) .await.unwrap().is_none());
    store.append_audit_event("ws-proj", Some(&run.id), Some(&t1.id), Some("agent-initial"), "task.claimed", "agent:agent-initial", json!({})).await.unwrap();
    store.append_audit_event("ws-proj", Some(&run.id), Some(&t2.id), Some("agent-other-task"), "task.claimed", "agent:agent-other-task", json!({})).await.unwrap();
    store.append_audit_event("ws-proj", Some(&run.id), Some(&t1.id), Some("agent-final"), "task.handoff", "agent:agent-final", json!({})).await.unwrap();
    store.append_audit_event("ws-proj", Some(&run.id), Some(&t1.id), None, "approval.resolved", "human_director", json!({})).await.unwrap();
    store.append_audit_event("ws-proj", Some(&run.id), Some(&t1.id), Some("   "), "task.note", "system", json!({})).await.unwrap();

    assert_eq!(store.find_latest_task_agent_id("ws-proj", &run.id, &t1.id).await.unwrap().as_deref(), Some("agent-final"));
    assert_eq!(store.find_latest_task_agent_id("ws-proj", &run.id, &t2.id).await.unwrap().as_deref(), Some("agent-other-task"));

    // 3. list_recent_discussion_messages returns the tail window in ascending chronological order.
    let ch = store.ensure_conflict_channel("ws-proj", &run.id, "conflict:proj", "Conflict discussion", vec![t1.id.clone(), t2.id.clone()], 40).await.unwrap();
    for i in 1..=8 {
        store.post_discussion_message(&ch.id, "system", "System", SenderType::System, None, &format!("msg-{i}"), None).await.unwrap();
        // Ensure strictly increasing RFC3339 timestamps across rapid inserts on Windows.
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }

    assert!(store.list_recent_discussion_messages(&ch.id, 0) .await.unwrap().is_empty());
    let recent = store.list_recent_discussion_messages(&ch.id, 3).await.unwrap();
    let contents: Vec<&str> = recent.iter().map(|m| m.content.as_str()).collect();
    assert_eq!(contents, vec!["msg-6", "msg-7", "msg-8"]);
}

#[tokio::test]
async fn resolve_or_create_workspace_by_path_groups_same_path_and_splits_distinct_paths() {
    let store = Store::in_memory().await.unwrap();

    // First resolution creates the workspace with normalized path & basename default name.
    let (ws_a1, created_a1) = store.resolve_or_create_workspace_by_path(r"D:\Projects\Alpha-Repo\", None, Some("Alpha backend"), Some(IsolationMode::GitWorktree)).await.unwrap();
    assert!(created_a1);
    assert_eq!(ws_a1.name, "Alpha-Repo");
    assert_eq!(ws_a1.root_path, "D:/Projects/Alpha-Repo");

    // Same working path expressed with lowercase drive, forward slashes, and \\?\ prefix reuses ws_a1.
    let (ws_a2, created_a2) = store.resolve_or_create_workspace_by_path(r"\\?\d:\projects\.\sub\..\alpha-repo/", Some("Ignored Rename"), None, None).await.unwrap();
    assert!(!created_a2);
    assert_eq!(ws_a2.id, ws_a1.id);

    // get_workspace_by_root also matches normalized and Windows case-insensitive forms.
    let found = store.get_workspace_by_root("d:/PROJECTS/alpha-repo/").await.unwrap().expect("workspace should match case-insensitively");
    assert_eq!(found.id, ws_a1.id);

    // create_workspace rejects equivalent path key with Conflict.
    let dup_err = store.create_workspace(make_workspace("ws-dup", "d:/projects/alpha-repo")).await.unwrap_err();
    assert!(matches!(dup_err, LokiroError::Conflict(_)));

    // A distinct working path creates a separate workspace bucket.
    let (ws_b, created_b) = store.resolve_or_create_workspace_by_path("/tmp/beta-service/", Some("Beta"), None, None).await.unwrap();
    assert!(created_b);
    assert_ne!(ws_b.id, ws_a1.id);
    assert_eq!(ws_b.root_path, "/tmp/beta-service");
    assert_eq!(ws_b.name, "Beta");

    // Tasks across multiple workspaces are retrieved in a single query via list_all_workspace_tasks.
    add_task(&store, "t-a1", &ws_a1.id, TaskStatus::Ready, IsolationMode::GitWorktree, &["src/**"]).await;
    add_task(&store, "t-b1", &ws_b.id, TaskStatus::Running, IsolationMode::GitWorktree, &["api/**"]).await;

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
    ).bind("ws-legacy-1").bind("Legacy Primary").bind(r"D:\Workspace\DemoRepo\").bind(Some("first")).bind("git_worktree").bind(t1).bind(t1).execute(store.pool()).await.unwrap();

    sqlx::query(
        "INSERT INTO workspaces (id, name, root_path, description, default_isolation, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
    ).bind("ws-legacy-2").bind("Legacy Duplicate").bind("d:/workspace/demorepo").bind(Some("second")).bind("git_worktree").bind(t2).bind(t2).execute(store.pool()).await.unwrap();

    add_task(&store, "task-primary", "ws-legacy-1", TaskStatus::Ready, IsolationMode::GitWorktree, &[]).await;
    add_task(&store, "task-dup", "ws-legacy-2", TaskStatus::InReview, IsolationMode::GitWorktree, &[]).await;

    // Create colliding context doc slugs on both workspaces to verify collision-safe migration.
    let now = Utc::now();
    for (doc_id, ws_id) in [("doc-p", "ws-legacy-1"), ("doc-d", "ws-legacy-2")] {
        store.create_context_doc(
                MasterContextDoc {
                    id: doc_id.to_string(), workspace_id: ws_id.to_string(), slug: "architecture".to_string(), title: format!("Doc {doc_id}"), content: "content".to_string(),
                    version: 1, pinned: true, tags: vec![], updated_by: "human".to_string(), created_at: now, updated_at: now,
                },
                "init",
            ).await.unwrap();
    }

    // Attach shared sessions to the duplicate workspace.
    store.upsert_shared_session(SharedSessionRecord {
            scope_key: "ws:ws-legacy-2".to_string(), parent_task_id: "task-dup".to_string(), conversation_id: "conv-dup-1".to_string(), provider: AgentProvider::Antigravity,
            transport: AgentTransport::AntigravityConversation, model: Some("gemini-pro-orchestrator-neon".to_string()), turns_json: json!([]), updated_at: now,
        }).await.unwrap();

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
    let ws_sessions = store.list_shared_sessions_for_workspace("ws-legacy-1").await.unwrap();
    assert_eq!(ws_sessions.len(), 1);
    assert_eq!(ws_sessions[0].scope_key, "ws:ws-legacy-1");
    assert_eq!(ws_sessions[0].conversation_id, "conv-dup-1");

    // Re-running consolidation is idempotent (0 duplicates left).
    assert_eq!(store.consolidate_duplicate_path_workspaces().await.unwrap(), 0);
}

#[tokio::test]
async fn shared_sessions_queries_filter_strictly_by_scope_and_workspace() {
    use lokiro_store::SharedSessionRecord;

    let store = Store::in_memory().await.unwrap();
    let ws1 = store.create_workspace(make_workspace("ws-sess-1", "/tmp/ws-sess-1")).await.unwrap();
    let ws2 = store.create_workspace(make_workspace("ws-sess-2", "/tmp/ws-sess-2")).await.unwrap();

    let t1 = add_task(&store, "t-s1", &ws1.id, TaskStatus::Ready, IsolationMode::GitWorktree, &[]).await;
    let t2 = add_task(&store, "t-s2", &ws2.id, TaskStatus::Ready, IsolationMode::GitWorktree, &[]).await;

    let plan1 = compile_workflow(std::slice::from_ref(&t1), &[], &[], &CompileOptions { entry_task_ids: vec![t1.id.clone()], include_pinned_context: false }).unwrap();
    let (run1, _, _) = store.start_run(&ws1.id, plan1, "tester").await.unwrap();

    let plan2 = compile_workflow(std::slice::from_ref(&t2), &[], &[], &CompileOptions { entry_task_ids: vec![t2.id.clone()], include_pinned_context: false }).unwrap();
    let (run2, _, _) = store.start_run(&ws2.id, plan2, "tester").await.unwrap();

    let now = Utc::now();
    // Workspace 1 has ws-level, ws+run-level, and legacy run-level shared sessions.
    for (scope, parent, cid) in [
        (format!("ws:{}", ws1.id), "t-s1", "conv-ws1-base"), (format!("ws:{}:run:{}", ws1.id, run1.id), "t-s1", "conv-ws1-nsrun"), (run1.id.clone(), "t-s1", "conv-ws1-run"),
        (format!("ws:{}", ws2.id), "t-s2", "conv-ws2-base"), (run2.id.clone(), "t-s2", "conv-ws2-run"),
    ] {
        store.upsert_shared_session(SharedSessionRecord {
                scope_key: scope, parent_task_id: parent.to_string(), conversation_id: cid.to_string(), provider: AgentProvider::Antigravity,
                transport: AgentTransport::AntigravityConversation, model: Some("gemini-pro-orchestrator-neon".to_string()), turns_json: json!([]), updated_at: now,
            }).await.unwrap();
    }

    let scope_only = store.list_shared_sessions_for_scope(&format!("ws:{}", ws1.id)).await.unwrap();
    assert_eq!(scope_only.len(), 1);
    assert_eq!(scope_only[0].conversation_id, "conv-ws1-base");

    let ws1_sessions = store.list_shared_sessions_for_workspace(&ws1.id).await.unwrap();
    let ws1_cids: Vec<&str> = ws1_sessions.iter().map(|r| r.conversation_id.as_str()).collect();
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
async fn advance_run_gates_parent_unlock_on_pending_merges_and_conflicts() {
    use lokiro_core::{ApprovalKind, ApprovalRequest};
    use lokiro_store::{ PendingWorktreeMergeRecord, WorktreeConflictStatus, WorktreeMergeConflictRecord };

    let store = seed_ws("ws-gate", "/tmp/gate", &[]).await;
    reg_agent(&store, "w-gate", "ws-gate").await;

    let mut parent = make_task("p-gate", "ws-gate", TaskStatus::Ready, IsolationMode::GitWorktree, &["src/**"]);
    parent.approval_policy = ApprovalPolicy::None;
    store.create_task(parent).await.unwrap();

    let child = store.create_subtask(CreateSubtaskInput {
            workspace_id: "ws-gate".to_string(), parent_task_id: "p-gate".to_string(), title: "Leaf Child".to_string(),
            description: "Child task with pending merge".to_string(), created_by_type: TaskAuthorType::Agent, created_by_id: "planner".to_string(), priority: None,
            isolation_mode: Some(IsolationMode::GitWorktree), approval_policy: Some(ApprovalPolicy::None), write_scope: vec!["src/a.rs".to_string()], read_scope: Vec::new(), preferred_provider: None, edge_kind: None, metadata: None,
        }).await.unwrap();

    let tasks = store.list_tasks("ws-gate", None).await.unwrap();
    let edges = store.list_edges("ws-gate",).await.unwrap();
    let plan = compile_workflow(&tasks, &edges, &["p-gate".to_string()], &CompileOptions { entry_task_ids: vec!["p-gate".to_string()], include_pinned_context: false }).unwrap();
    assert_eq!(plan.tasks.len(), 2);

    let (run, _, _) = store.start_run("ws-gate", plan, "human_director").await.unwrap();

    // Register a pending worktree merge BEFORE child finishes and gets approved.
    let now = Utc::now();
    store.upsert_pending_worktree_merge(PendingWorktreeMergeRecord {
            run_id: run.id.clone(), task_id: child.task.id.clone(), repo_root: "/tmp/gate".to_string(), worktree_path: "/tmp/gate/.lokiro/wt/child".to_string(), branch: "lokiro/gate/child".to_string(), target_branch: "main".to_string(), created_at: now,
        }).await.unwrap();

    store.claim_task_atomic("ws-gate", Some(&run.id), &child.task.id, "w-gate", Some(120)).await.unwrap();
    let handoff = store.submit_task_handoff("ws-gate", Some(&run.id), &child.task.id, "w-gate", "Child finished", None, false).await.unwrap();
    assert_eq!(handoff.task_status, TaskStatus::InReview);
    let approval_id = handoff.approval_id.unwrap();

    // Approve child -> child becomes Done, but pending_worktree_merges must hold parent blocked!
    store.resolve_approval(&approval_id, true, "human_director", Some("looks good")).await.unwrap();
    let held_pending = store.advance_run(&run.id).await.unwrap();
    assert_eq!(held_pending.status, RunStatus::Running);
    assert_eq!(store.get_task("p-gate").await.unwrap().status, TaskStatus::Blocked);

    // Even if pending_worktree_merges is taken while conflict is resolving, parent stays held in Running.
    let _ = store.take_pending_worktree_merge(&run.id, &child.task.id).await.unwrap();
    store.upsert_worktree_merge_conflict(WorktreeMergeConflictRecord {
            id: "conf-gate-1".to_string(), workspace_id: "ws-gate".to_string(), run_id: run.id.clone(), incoming_task_id: child.task.id.clone(),
            incoming_agent_id: Some("w-gate".to_string()), counterparty_task_id: None, counterparty_agent_id: None, branch: "lokiro/gate/child".to_string(),
            target_branch: "main".to_string(), worktree_path: "/tmp/gate/.lokiro/wt/child".to_string(), conflicted_files: vec!["src/a.rs".to_string()],
            conflict_channel_id: None, status: WorktreeConflictStatus::Resolving, rounds_attempted: 1, resolved_merge_sha: None, resolution_summary: None, last_error: None, created_at: now, updated_at: now, resolved_at: None,
        }).await.unwrap();

    let held_resolving = store.advance_run(&run.id).await.unwrap();
    assert_eq!(held_resolving.status, RunStatus::Running);
    assert_eq!(store.get_task("p-gate").await.unwrap().status, TaskStatus::Blocked);

    // Escalate conflict + create FileConflictOverride approval -> transitions to WaitingApproval.
    store.update_worktree_merge_conflict_status("conf-gate-1", WorktreeConflictStatus::Escalated, Some(2), None, None, Some("Needs human review")).await.unwrap();
    let override_app = store.create_approval(ApprovalRequest {
            id: "app-override-gate".to_string(), workspace_id: "ws-gate".to_string(), run_id: Some(run.id.clone()), task_id: Some(child.task.id.clone()),
            agent_id: Some("w-gate".to_string()), kind: ApprovalKind::FileConflictOverride, title: "Conflict override".to_string(),
            description: "Resolve merge conflict".to_string(), payload: json!({ "conflict_id": "conf-gate-1" }), status: ApprovalStatus::Pending, decided_by: None, decision_note: None, created_at: Utc::now(), decided_at: None,
        }).await.unwrap();

    let held_escalated = store.advance_run(&run.id).await.unwrap();
    assert_eq!(held_escalated.status, RunStatus::WaitingApproval);
    assert_eq!(store.get_task("p-gate").await.unwrap().status, TaskStatus::Blocked);
    let audit = store.list_timeline("ws-gate", Some(&run.id), None, None, Some(50)).await.unwrap();
    assert!(audit.iter().any(|e| e.event_type == "run.waiting_approval"), "escalated conflict must emit run.waiting_approval");

    // Resolving only the conflict record while FileConflictOverride approval is still pending
    // must STILL hold WaitingApproval until the pending override approval is cleared.
    store.update_worktree_merge_conflict_status("conf-gate-1", WorktreeConflictStatus::Resolved, Some(3), Some("abc1234"), Some("Merged cleanly"), None).await.unwrap();
    let held_override = store.advance_run(&run.id).await.unwrap();
    assert_eq!(held_override.status, RunStatus::WaitingApproval);

    // Clear FileConflictOverride approval -> parent unlocks immediately!
    store.resolve_approval_with_options(&override_app.id, true, "human_director", Some("approved"), false).await.unwrap();
    let unlocked = store.advance_run(&run.id).await.unwrap();
    assert_eq!(unlocked.status, RunStatus::Running);
    assert_eq!(store.get_task("p-gate").await.unwrap().status, TaskStatus::Ready);
}

#[tokio::test]
async fn advance_run_holds_completion_until_parent_pending_merge_cleared() {
    use lokiro_store::PendingWorktreeMergeRecord;

    let store = seed_ws("ws-final-gate", "/tmp/final-gate", &[]).await;
    reg_agent(&store, "w-final", "ws-final-gate").await;

    let mut parent = make_task("p-final", "ws-final-gate", TaskStatus::Ready, IsolationMode::GitWorktree, &["src/**"]);
    parent.approval_policy = ApprovalPolicy::None;
    store.create_task(parent).await.unwrap();

    let child = store.create_subtask(CreateSubtaskInput {
            workspace_id: "ws-final-gate".to_string(), parent_task_id: "p-final".to_string(), title: "Leaf".to_string(), description: "Single leaf".to_string(),
            created_by_type: TaskAuthorType::Agent, created_by_id: "planner".to_string(), priority: None, isolation_mode: Some(IsolationMode::GitWorktree),
            approval_policy: Some(ApprovalPolicy::None), write_scope: vec!["src/leaf.rs".to_string()], read_scope: Vec::new(), preferred_provider: None, edge_kind: None, metadata: None,
        }).await.unwrap();

    let tasks = store.list_tasks("ws-final-gate", None).await.unwrap();
    let edges = store.list_edges("ws-final-gate").await.unwrap();
    let plan = compile_workflow(&tasks, &edges, &["p-final".to_string()], &CompileOptions { entry_task_ids: vec!["p-final".to_string()], include_pinned_context: false }).unwrap();
    let (run, _, _) = store.start_run("ws-final-gate", plan, "human_director").await.unwrap();

    // Complete & approve child so parent unlocks.
    store.claim_task_atomic("ws-final-gate", Some(&run.id), &child.task.id, "w-final", Some(120)).await.unwrap();
    let leaf_h = store.submit_task_handoff("ws-final-gate", Some(&run.id), &child.task.id, "w-final", "leaf done", None, false).await.unwrap();
    store.resolve_approval(&leaf_h.approval_id.unwrap(), true, "human_director", None).await.unwrap();
    assert_eq!(store.get_task("p-final").await.unwrap().status, TaskStatus::Ready);

    // Parent starts with a persisted pending worktree merge and self-submits handoff -> Done.
    store.upsert_pending_worktree_merge(PendingWorktreeMergeRecord {
            run_id: run.id.clone(), task_id: "p-final".to_string(), repo_root: "/tmp/final-gate".to_string(), worktree_path: "/tmp/final-gate/.lokiro/wt/parent".to_string(),
            branch: "lokiro/final/parent".to_string(), target_branch: "main".to_string(), created_at: Utc::now(),
        }).await.unwrap();
    store.claim_task_atomic("ws-final-gate", Some(&run.id), "p-final", "w-final", Some(120)).await.unwrap();
    let parent_h = store.submit_task_handoff("ws-final-gate", Some(&run.id), "p-final", "w-final", "parent rollup complete", None, false).await.unwrap();
    assert_eq!(parent_h.task_status, TaskStatus::Done);

    // Run must NOT complete while parent merge is still pending.
    let held = store.advance_run(&run.id).await.unwrap();
    assert_eq!(held.status, RunStatus::Running);
    assert!(held.finished_at.is_none());

    // Once pending merge is cleared, run immediately completes.
    let taken = store.take_pending_worktree_merge(&run.id, "p-final").await.unwrap();
    assert!(taken.is_some());
    let done = store.advance_run(&run.id).await.unwrap();
    assert_eq!(done.status, RunStatus::Completed);
    assert!(done.finished_at.is_some());
}

#[tokio::test]
async fn create_subtask_defaults_human_to_none_and_agent_to_on_complete() {
    let store = seed_ws("ws-sub-pol", "/tmp/sub-pol", &[]).await;
    reg_agent(&store, "w-pol", "ws-sub-pol").await;

    let root = make_task("root-pol", "ws-sub-pol", TaskStatus::Ready, IsolationMode::GitWorktree, &["src/**"]);
    store.create_task(root).await.unwrap();

    // Human-created branch node defaults to ApprovalPolicy::None when omitted.
    let human_branch = store.create_subtask(CreateSubtaskInput {
            workspace_id: "ws-sub-pol".to_string(), parent_task_id: "root-pol".to_string(), title: "Human Mid-Level Branch".to_string(),
            description: "Will be decomposed into leaf subtasks".to_string(), created_by_type: TaskAuthorType::Human, created_by_id: "human_director".to_string(),
            priority: None, isolation_mode: None, approval_policy: None, write_scope: vec!["src/mid/**".to_string()], read_scope: Vec::new(), preferred_provider: None, edge_kind: None, metadata: None,
        }).await.unwrap();
    assert_eq!(human_branch.task.approval_policy, ApprovalPolicy::None);

    // Explicit approval_policy is still respected for human-created subtasks.
    let human_explicit = store.create_subtask(CreateSubtaskInput {
            workspace_id: "ws-sub-pol".to_string(), parent_task_id: "root-pol".to_string(), title: "Human Explicit Review".to_string(),
            description: "Explicitly requires OnComplete".to_string(), created_by_type: TaskAuthorType::Human, created_by_id: "human_director".to_string(), priority: None,
            isolation_mode: None, approval_policy: Some(ApprovalPolicy::OnComplete), write_scope: vec!["src/explicit.rs".to_string()], read_scope: Vec::new(), preferred_provider: None, edge_kind: None, metadata: None,
        }).await.unwrap();
    assert_eq!(human_explicit.task.approval_policy, ApprovalPolicy::OnComplete);

    // Agent-created child under human_branch still defaults to ApprovalPolicy::OnComplete.
    let agent_leaf = store.create_subtask(CreateSubtaskInput {
            workspace_id: "ws-sub-pol".to_string(), parent_task_id: human_branch.task.id.clone(), title: "Agent Leaf Under Human Branch".to_string(),
            description: "Leaf implementation".to_string(), created_by_type: TaskAuthorType::Agent, created_by_id: "planner".to_string(), priority: None, isolation_mode: None,
            approval_policy: None, write_scope: vec!["src/mid/leaf.rs".to_string()], read_scope: Vec::new(), preferred_provider: None, edge_kind: None, metadata: None,
        }).await.unwrap();
    assert_eq!(agent_leaf.task.approval_policy, ApprovalPolicy::OnComplete);

    // Verify Bottom-Up roll-up: human_branch (decomposed) auto-completes (Done),
    // while agent_leaf (leaf) still goes through Human Acceptance Gate (InReview).
    let tasks = store.list_tasks("ws-sub-pol", None).await.unwrap();
    let edges = store.list_edges("ws-sub-pol").await.unwrap();
    let plan = compile_workflow(&tasks, &edges, std::slice::from_ref(&human_branch.task.id), &CompileOptions { entry_task_ids: vec![human_branch.task.id.clone()], include_pinned_context: false }).unwrap();
    assert!(plan.human_confirm_task_ids.contains(&agent_leaf.task.id));
    assert!(!plan.human_confirm_task_ids.contains(&human_branch.task.id));

    let (run, _, _) = store.start_run("ws-sub-pol", plan, "human_director").await.unwrap();
    store.claim_task_atomic("ws-sub-pol", Some(&run.id), &agent_leaf.task.id, "w-pol", Some(120)).await.unwrap();
    let leaf_h = store.submit_task_handoff("ws-sub-pol", Some(&run.id), &agent_leaf.task.id, "w-pol", "leaf done", None, false).await.unwrap();
    assert_eq!(leaf_h.task_status, TaskStatus::InReview);
    store.resolve_approval(&leaf_h.approval_id.unwrap(), true, "human_director", None).await.unwrap();

    // Now human_branch unlocks and auto-completes to Done!
    store.claim_task_atomic("ws-sub-pol", Some(&run.id), &human_branch.task.id, "w-pol", Some(120)).await.unwrap();
    let branch_h = store.submit_task_handoff("ws-sub-pol", Some(&run.id), &human_branch.task.id, "w-pol", "branch rollup done", None, false).await.unwrap();
    assert_eq!(branch_h.task_status, TaskStatus::Done);
    assert!(branch_h.approval_id.is_none());
    let done_run = store.advance_run(&run.id).await.unwrap();
    assert_eq!(done_run.status, RunStatus::Completed);
}

#[tokio::test]
async fn delete_task_cascades_multilevel_tree_and_pure_edge_branches() {
    let store = seed_ws("ws-cascade-tree", "/tmp/cascade-tree", &[]).await;

    // Multi-level tree: root -> child -> grandchild + cancelled_child
    let root = make_task("t-root", "ws-cascade-tree", TaskStatus::Blocked, IsolationMode::SharedLock, &[]);
    let mut child = make_task("t-child", "ws-cascade-tree", TaskStatus::Blocked, IsolationMode::SharedLock, &[]);
    child.parent_task_id = Some("t-root".to_string());
    let mut grandchild = make_task("t-grandchild", "ws-cascade-tree", TaskStatus::Ready, IsolationMode::SharedLock, &[]);
    grandchild.parent_task_id = Some("t-child".to_string());
    let mut cancelled_child = make_task("t-cancelled", "ws-cascade-tree", TaskStatus::Cancelled, IsolationMode::SharedLock, &[]);
    cancelled_child.parent_task_id = Some("t-root".to_string());

    // Pure-edge branch (parent_task_id = None): t-root -> t-edge-c1 -> t-edge-g1
    let edge_c1 = make_task("t-edge-c1", "ws-cascade-tree", TaskStatus::Ready, IsolationMode::SharedLock, &[]);
    let edge_g1 = make_task("t-edge-g1", "ws-cascade-tree", TaskStatus::Ready, IsolationMode::SharedLock, &[]);
    // Standalone unrelated node must survive
    let standalone = make_task("t-standalone", "ws-cascade-tree", TaskStatus::Ready, IsolationMode::SharedLock, &[]);

    for t in [root, child, grandchild, cancelled_child, edge_c1, edge_g1, standalone] { store.create_task(t).await.unwrap(); }

    for (eid, from, to) in [
        ("e-rc", "t-root", "t-child"), ("e-cg", "t-child", "t-grandchild"), ("e-rx", "t-root", "t-cancelled"), ("e-re1", "t-root", "t-edge-c1"), ("e-e1g1", "t-edge-c1", "t-edge-g1"),
    ] { add_edge(&store, eid.to_string(), "ws-cascade-tree".to_string(), from.to_string(), to.to_string(), EdgeKind::HardDependency).await; }

    let outcome = store.delete_task("t-root").await.unwrap();
    assert_eq!(outcome.workspace_id, "ws-cascade-tree");
    assert_eq!(outcome.deleted_task_ids[0], "t-root");
    assert_eq!(outcome.deleted_task_ids.len(), 6);
    for id in ["t-root", "t-child", "t-grandchild", "t-cancelled", "t-edge-c1", "t-edge-g1"] {
        assert!(outcome.deleted_task_ids.iter().any(|d| d == id));
        assert!(matches!(store.get_task(id).await, Err(LokiroError::NotFound(_))));
    }
    assert!(store.get_task("t-standalone").await.is_ok());
    assert!(store.list_edges("ws-cascade-tree").await.unwrap().is_empty());

    let timeline = store.list_timeline("ws-cascade-tree", None, Some(0), None, Some(50)).await.unwrap();
    let root_ev = timeline.iter().find(|e| e.event_type == "task.deleted" && e.task_id.as_deref() == Some("t-root")).expect("root task.deleted event");
    assert_eq!(root_ev.payload["deleted_task_ids"].as_array().unwrap().len(), 6);
    assert_eq!(root_ev.payload["cascaded_child_ids"].as_array().unwrap().len(), 5);
    let gc_ev = timeline.iter().find(|e| e.event_type == "task.deleted" && e.task_id.as_deref() == Some("t-grandchild")).expect("grandchild task.deleted event");
    assert_eq!(gc_ev.payload["parent_task_id"], "t-child");
    assert_eq!(gc_ev.payload["cascaded_from_task_id"], "t-root");
}

#[tokio::test]
async fn delete_task_protects_diamond_shared_node_until_common_ancestor_deleted() {
    let store = seed_ws("ws-diamond-1", "/tmp/diamond-1", &[]).await;

    // Diamond 1: p1 -> shared, p2 -> shared (shared.parent_task_id = None).
    // Deleting p1 alone must preserve shared because p2 still depends on it.
    for id in ["d1-p1", "d1-p2", "d1-shared"] { add_task(&store, id, "ws-diamond-1", TaskStatus::Ready, IsolationMode::SharedLock, &[]).await; }
    for (eid, from, to) in [("ed1-1", "d1-p1", "d1-shared"), ("ed1-2", "d1-p2", "d1-shared")] {
        add_edge(&store, eid.to_string(), "ws-diamond-1".to_string(), from.to_string(), to.to_string(), EdgeKind::HardDependency).await;
    }

    let out1 = store.delete_task("d1-p1").await.unwrap();
    assert_eq!(out1.deleted_task_ids, vec!["d1-p1".to_string()]);
    assert!(store.get_task("d1-shared").await.is_ok());
    assert!(store.get_task("d1-p2").await.is_ok());

    // Diamond 2: top -> p1, top -> p2, p1 -> shared, p2 -> shared.
    // Deleting common ancestor top must cascade p1, p2, AND shared together.
    store.create_workspace(make_workspace("ws-diamond-2", "/tmp/diamond-2")).await.unwrap();
    for id in ["d2-top", "d2-p1", "d2-p2", "d2-shared"] { add_task(&store, id, "ws-diamond-2", TaskStatus::Ready, IsolationMode::SharedLock, &[]).await; }
    for (eid, from, to) in [
        ("ed2-1", "d2-top", "d2-p1"), ("ed2-2", "d2-top", "d2-p2"), ("ed2-3", "d2-p1", "d2-shared"), ("ed2-4", "d2-p2", "d2-shared"),
    ] { add_edge(&store, eid.to_string(), "ws-diamond-2".to_string(), from.to_string(), to.to_string(), EdgeKind::HardDependency).await; }

    let out2 = store.delete_task("d2-top").await.unwrap();
    assert_eq!(out2.deleted_task_ids.len(), 4);
    for id in ["d2-top", "d2-p1", "d2-p2", "d2-shared"] { assert!(matches!(store.get_task(id).await, Err(LokiroError::NotFound(_)))); }
}

#[tokio::test]
async fn delete_task_terminates_safely_on_cyclic_edges() {
    use lokiro_store::repo::collect_cascade_delete_task_ids;

    // Pure algorithm checks on cycles and self-loops
    let tasks = vec![("a".to_string(), None), ("b".to_string(), None), ("c".to_string(), None)];
    // Attached cycle a -> b, b -> c, c -> b: b has surviving incoming parent c, terminates cleanly.
    let attached_cycle = vec![("a".to_string(), "b".to_string()), ("b".to_string(), "c".to_string()), ("c".to_string(), "b".to_string()), ("a".to_string(), "a".to_string())];
    assert_eq!(collect_cascade_delete_task_ids("a", &tasks, &attached_cycle), vec!["a".to_string()]);

    // Parent-id cycle: p1.parent = p2, p2.parent = p1
    let parent_cycle = vec![("p1".to_string(), Some("p2".to_string())), ("p2".to_string(), Some("p1".to_string()))];
    assert_eq!(collect_cascade_delete_task_ids("p1", &parent_cycle, &[]), vec!["p1".to_string(), "p2".to_string()]);

    // SQLite store check with mutual 2-cycle a -> b -> a
    let store = seed_ws("ws-cycle", "/tmp/cycle", &[]).await;
    for id in ["cyc-a", "cyc-b"] { add_task(&store, id, "ws-cycle", TaskStatus::Ready, IsolationMode::SharedLock, &[]).await; }
    add_edge(&store, "e-ab".to_string(), "ws-cycle".to_string(), "cyc-a".to_string(), "cyc-b".to_string(), EdgeKind::HardDependency).await;
    add_edge(&store, "e-ba".to_string(), "ws-cycle".to_string(), "cyc-b".to_string(), "cyc-a".to_string(), EdgeKind::SoftContext).await;

    let outcome = store.delete_task("cyc-a").await.unwrap();
    assert_eq!(outcome.deleted_task_ids, vec!["cyc-a".to_string(), "cyc-b".to_string()]);
    assert!(store.list_tasks("ws-cycle", None).await.unwrap().is_empty());
}

#[tokio::test]
async fn delete_parent_cascades_child_resources_and_advances_active_run() {
    use lokiro_store::{PendingWorktreeMergeRecord, SharedSessionRecord};

    let store = seed_ws("ws-res-1", "/tmp/res-1", &[]).await;
    store.create_workspace(make_workspace("ws-res-2", "/tmp/res-2")).await.unwrap();
    reg_agent(&store, "ag-child", "ws-res-1").await;

    // Graph in ws-res-1: ext-parent -> sub-parent -> sub-child
    // Deleting sub-parent cascades sub-child, cleans child's agent/approval/lease/worktree/shared_sessions,
    // and advances the active workflow run to unlock ext-parent!
    let mut ext_parent = make_task("ext-parent", "ws-res-1", TaskStatus::Ready, IsolationMode::SharedLock, &["src/ext.rs"]);
    ext_parent.approval_policy = ApprovalPolicy::None;
    let mut sub_parent = make_task("sub-parent", "ws-res-1", TaskStatus::Ready, IsolationMode::SharedLock, &["src/sub_p.rs"]);
    sub_parent.parent_task_id = Some("ext-parent".to_string());
    let mut sub_child = make_task("sub-child", "ws-res-1", TaskStatus::Ready, IsolationMode::SharedLock, &["src/sub_c.rs"]);
    sub_child.parent_task_id = Some("sub-parent".to_string());
    store.create_task(ext_parent).await.unwrap();
    store.create_task(sub_parent).await.unwrap();
    store.create_task(sub_child).await.unwrap();

    for (eid, from, to) in [("e-ext-subp", "ext-parent", "sub-parent"), ("e-subp-subc", "sub-parent", "sub-child")] {
        add_edge(&store, eid.to_string(), "ws-res-1".to_string(), from.to_string(), to.to_string(), EdgeKind::HardDependency).await;
    }

    let tasks = store.list_tasks("ws-res-1", None).await.unwrap();
    let edges = store.list_edges("ws-res-1").await.unwrap();
    let plan = compile_workflow(&tasks, &edges, &["ext-parent".to_string()], &CompileOptions { entry_task_ids: vec!["ext-parent".to_string()], include_pinned_context: false }).unwrap();
    let (run, _, _) = store.start_run("ws-res-1", plan, "human_director").await.unwrap();

    // Claim sub-child (leaf): makes ag-child busy and creates an active file lease.
    store.claim_task_atomic("ws-res-1", Some(&run.id), "sub-child", "ag-child", Some(120)).await.unwrap();

    // Create pending approval on sub-child.
    let child_app = add_approval(&store, "app-sub-child", "ws-res-1", Some(&run.id), Some("sub-child"), Some("ag-child"), lokiro_core::ApprovalKind::CommandExecution, "Child command approval").await;

    // Persist pending worktree merge record for sub-child.
    let now = Utc::now();
    store.upsert_pending_worktree_merge(PendingWorktreeMergeRecord {
            run_id: run.id.clone(), task_id: "sub-child".to_string(), repo_root: "/tmp/res-1".to_string(), worktree_path: "/tmp/res-1/.lokiro/worktrees/sub-child".to_string(),
            branch: "lokiro/sub-child".to_string(), target_branch: "main".to_string(), created_at: now,
        }).await.unwrap();

    // Persist shared_sessions for sub-parent across all ws-res-1 scope formats + an unrelated ws-res-2 session.
    for (scope, parent, cid) in [
        ("ws:ws-res-1".to_string(), "sub-parent", "conv-ws1-base"), (format!("ws:ws-res-1:run:{}", run.id), "sub-parent", "conv-ws1-nsrun"), (run.id.clone(), "sub-parent", "conv-ws1-legacy-run"), ("ws:ws-res-2".to_string(), "sub-parent", "conv-ws2-keep"),
    ] {
        store.upsert_shared_session(SharedSessionRecord {
                scope_key: scope, parent_task_id: parent.to_string(), conversation_id: cid.to_string(), provider: AgentProvider::Codex, transport: AgentTransport::McpStreamableHttp, model: None, turns_json: json!([]), updated_at: now,
            }).await.unwrap();
    }

    let outcome = store.delete_task("sub-parent").await.unwrap();
    assert_eq!(outcome.workspace_id, "ws-res-1");
    assert_eq!(outcome.deleted_task_ids, vec!["sub-parent".to_string(), "sub-child".to_string()]);
    assert_eq!(outcome.expired_approval_ids, vec![child_app.id.clone()]);
    assert_eq!(outcome.orphaned_worktrees.len(), 1);
    assert_eq!(outcome.orphaned_worktrees[0].task_id, "sub-child");

    // Both sub-parent and sub-child are gone; ext-parent remains and is unlocked to Ready!
    assert!(matches!(store.get_task("sub-parent").await, Err(LokiroError::NotFound(_))));
    assert!(matches!(store.get_task("sub-child").await, Err(LokiroError::NotFound(_))));
    assert_eq!(store.get_task("ext-parent").await.unwrap().status, TaskStatus::Ready);

    // Agent freed, approval expired, leases & pending worktrees cleared, ws-res-1 shared sessions removed.
    let agent = store.get_agent("ag-child").await.unwrap();
    assert_eq!(agent.status, AgentStatus::Idle);
    assert_eq!(agent.current_task_id, None);
    assert_eq!(store.get_approval(&child_app.id).await.unwrap().status, ApprovalStatus::Expired);
    assert!(store.list_active_leases("ws-res-1").await.unwrap().is_empty());
    assert!(store.take_pending_worktree_merge(&run.id, "sub-child") .await.unwrap().is_none());
    assert!(store.list_shared_sessions_for_workspace("ws-res-1") .await.unwrap().is_empty());
    // Unrelated workspace's shared_session must be untouched!
    let ws2_sessions = store.list_shared_sessions_for_workspace("ws-res-2").await.unwrap();
    assert_eq!(ws2_sessions.len(), 1);
    assert_eq!(ws2_sessions[0].conversation_id, "conv-ws2-keep");

    // Active run advanced cleanly past deleted sub-child and sub-parent to unlock ext-parent.
    let run_after = store.get_run(&run.id).await.unwrap();
    assert_eq!(run_after.status, RunStatus::Running);
    assert_eq!(store.get_task("ext-parent").await.unwrap().status, TaskStatus::Ready);
}

#[tokio::test]
async fn dag_unlock_and_run_transitions_emit_task_updated_and_progress_guards_terminal_tasks() {
    let store = seed_ws("ws-sync-ev", "/tmp/ws-sync-ev", &[]).await;

    let parent = make_task("p-ev", "ws-sync-ev", TaskStatus::Backlog, IsolationMode::SharedLock, &[]);
    let mut child = make_task("c-ev", "ws-sync-ev", TaskStatus::Backlog, IsolationMode::GitWorktree, &["src/child.rs"]);
    child.parent_task_id = Some("p-ev".to_string());
    child.approval_policy = ApprovalPolicy::OnComplete;

    let mut done_parent = make_task("p-done-ev", "ws-sync-ev", TaskStatus::Done, IsolationMode::SharedLock, &[]);
    done_parent.parent_task_id = None;

    let p = store.create_task(parent).await.unwrap();
    let c = store.create_task(child).await.unwrap();
    let _ = store.create_task(done_parent).await.unwrap();

    let edge = add_edge(&store, "e-p-c".to_string(), "ws-sync-ev".to_string(), p.id.clone(), c.id.clone(), EdgeKind::HardDependency).await;

    let plan = compile_workflow(&[p.clone(), c.clone()], &[edge], &[], &CompileOptions { entry_task_ids: vec![p.id.clone()], include_pinned_context: false }).unwrap();

    let (run, _, _) = store.start_run("ws-sync-ev", plan.clone(), "human_director").await.unwrap();

    // 1. start_run must emit task.updated events for Backlog -> Ready/Blocked transitions
    let all_start_events = store.list_timeline("ws-sync-ev", None, None, None, Some(100)).await.unwrap();
    let start_events = store.list_timeline("ws-sync-ev", Some(&run.id), None, Some("task.updated"), Some(50)).await.unwrap();
    assert!(
        start_events.iter().any(|ev| { ev.task_id.as_deref() == Some("c-ev") && ev.payload["status"] == "ready" && ev.payload["previous_status"] == "backlog" }),
        "expected task.updated ready for child on start_run; got: {start_events:?}; all={all_start_events:?}; tasks={:?}",
        plan.tasks
    );
    assert!(start_events.iter().any(|ev| { ev.task_id.as_deref() == Some("p-ev") && ev.payload["status"] == "blocked" && ev.payload["previous_status"] == "backlog" }), "expected task.updated blocked for parent on start_run; got: {start_events:?}");

    // 2. Claim child, report active progress, handoff to in_review -> subsequent progress must be rejected
    reg_agent(&store, "ag-ev", "ws-sync-ev").await;
    store.claim_task_atomic("ws-sync-ev", Some(&run.id), "c-ev", "ag-ev", Some(120)).await.unwrap();
    store.report_task_progress("ws-sync-ev", Some(&run.id), "c-ev", "ag-ev", Some(40), "working").await.unwrap();
    let handoff = store.submit_task_handoff("ws-sync-ev", Some(&run.id), "c-ev", "ag-ev", "child done", None, true).await.unwrap();
    assert_eq!(handoff.task_status, TaskStatus::InReview);

    let err_in_review = store.report_task_progress("ws-sync-ev", Some(&run.id), "c-ev", "ag-ev", Some(90), "stale progress").await.expect_err("report_task_progress must reject in_review tasks");
    assert!(matches!(err_in_review, LokiroError::Conflict(_)));

    // 3. Approve child -> advance_run unlocks parent and emits task.updated (reason=prerequisites_unlocked)
    let app_id = handoff.approval_id.expect("approval id");
    store.resolve_approval(&app_id, true, "human_director", Some("LGTM")).await.unwrap();

    let err_done = store.report_task_progress("ws-sync-ev", Some(&run.id), "c-ev", "ag-ev", Some(99), "stale progress after done")
        .await.expect_err("report_task_progress must reject done tasks");
    assert!(matches!(err_done, LokiroError::Conflict(_)));

    let all_updates = store.list_timeline("ws-sync-ev", Some(&run.id), None, Some("task.updated"), Some(100)).await.unwrap();
    assert!(
        all_updates.iter().any(|ev| { ev.task_id.as_deref() == Some("p-ev") && ev.payload["status"] == "ready" && ev.payload["previous_status"] == "blocked" && ev.payload["reason"] == "prerequisites_unlocked" }),
        "expected task.updated prerequisites_unlocked for parent; got: {all_updates:?}"
    );
}

#[tokio::test]
async fn dag_independent_branches_unlock_without_waiting_for_other_branches() {
    let store = seed_ws("ws-dag-ind", "/tmp/ws-dag-ind", &[]).await;
    reg_agent(&store, "ag-a", "ws-dag-ind").await;
    reg_agent(&store, "ag-b", "ws-dag-ind").await;

    // Two independent branches: root -> branch_a -> leaf_a, and root -> branch_b -> leaf_b
    let root = make_task("root-ind", "ws-dag-ind", TaskStatus::Ready, IsolationMode::SharedLock, &["root/**"]);
    let mut branch_a = make_task("branch-a", "ws-dag-ind", TaskStatus::Backlog, IsolationMode::SharedLock, &["a/**"]);
    branch_a.parent_task_id = Some("root-ind".to_string());
    let mut leaf_a = make_task("leaf-a", "ws-dag-ind", TaskStatus::Backlog, IsolationMode::GitWorktree, &["a/leaf.rs"]);
    leaf_a.parent_task_id = Some("branch-a".to_string());
    let mut branch_b = make_task("branch-b", "ws-dag-ind", TaskStatus::Backlog, IsolationMode::SharedLock, &["b/**"]);
    branch_b.parent_task_id = Some("root-ind".to_string());
    let mut leaf_b = make_task("leaf-b", "ws-dag-ind", TaskStatus::Backlog, IsolationMode::GitWorktree, &["b/leaf.rs"]);
    leaf_b.parent_task_id = Some("branch-b".to_string());

    for t in [root, branch_a, leaf_a, branch_b, leaf_b] { store.create_task(t).await.unwrap(); }
    for (id, from, to) in [
        ("e-ra", "root-ind", "branch-a"), ("e-ab", "branch-a", "leaf-a"),
        ("e-rb", "root-ind", "branch-b"), ("e-bb", "branch-b", "leaf-b"),
    ] { add_edge(&store, id.to_string(), "ws-dag-ind".to_string(), from.to_string(), to.to_string(), EdgeKind::HardDependency).await; }

    let tasks = store.list_tasks("ws-dag-ind", None).await.unwrap();
    let edges = store.list_edges("ws-dag-ind").await.unwrap();
    let plan = compile_workflow(&tasks, &edges, &["root-ind".to_string()], &compile_opts(&["root-ind"])).unwrap();
    let (run, _, _) = store.start_run("ws-dag-ind", plan, "human_director").await.unwrap();

    // Claim both leaves; finish & approve leaf-a while leaf-b is still running
    store.claim_task_atomic("ws-dag-ind", Some(&run.id), "leaf-a", "ag-a", Some(120)).await.unwrap();
    store.claim_task_atomic("ws-dag-ind", Some(&run.id), "leaf-b", "ag-b", Some(120)).await.unwrap();
    let h_a = store.submit_task_handoff("ws-dag-ind", Some(&run.id), "leaf-a", "ag-a", "leaf-a done", None, false).await.unwrap();
    store.resolve_approval(&h_a.approval_id.unwrap(), true, "human_director", Some("LGTM")).await.unwrap();

    // branch-a MUST unlock to Ready immediately even while leaf-b is still running!
    assert_eq!(store.get_task("branch-a").await.unwrap().status, TaskStatus::Ready);
    assert_eq!(store.get_task("branch-b").await.unwrap().status, TaskStatus::Blocked);
    assert_eq!(store.get_task("root-ind").await.unwrap().status, TaskStatus::Blocked);
}

#[tokio::test]
async fn workspace_antigravity_project_id_persistence_update_and_consolidation() {
    let store = Store::in_memory().await.unwrap();

    // 1. Create workspace with antigravity_project_id and verify round-trip persistence.
    let mut ws1 = make_workspace("ws-beluga", r"D:\Users\Desktop\home\code\coding_space");
    ws1.name = "beluga-claw".to_string();
    ws1.antigravity_project_id = Some("  proj-beluga-1  ".to_string());
    let created = store.create_workspace(ws1).await.unwrap();
    assert_eq!(created.antigravity_project_id.as_deref(), Some("proj-beluga-1"));
    let fetched = store.get_workspace("ws-beluga").await.unwrap();
    assert_eq!(fetched.antigravity_project_id.as_deref(), Some("proj-beluga-1"));

    // 2. Create sibling child path workspace (must not collide with parent).
    let mut ws2 = make_workspace("ws-lokiro", r"D:\Users\Desktop\home\code\coding_space\lokiro");
    ws2.name = "lokiro".to_string();
    store.create_workspace(ws2).await.unwrap();

    // 3. update_workspace updates name, root_path (with uniqueness check), isolation, and project ID.
    let conflict = store.update_workspace(
            "ws-beluga", WorkspaceUpdatePatch { root_path: Some("d:/users/desktop/home/code/coding_space/lokiro/".to_string()), ..Default::default() },
        ).await.expect_err("updating root_path to an existing workspace key must fail");
    assert!(matches!(conflict, LokiroError::Conflict(_)));

    let updated = store.update_workspace(
            "ws-beluga",
            WorkspaceUpdatePatch {
                name: Some("beluga-claw-renamed".to_string()), description: Some(Some("Updated desc".to_string())), default_isolation: Some(IsolationMode::GitWorktree), antigravity_project_id: Some(Some("proj-beluga-2".to_string())),
                ..Default::default()
            },
        ).await.unwrap();
    assert_eq!(updated.name, "beluga-claw-renamed");
    assert_eq!(updated.description.as_deref(), Some("Updated desc"));
    assert_eq!(updated.default_isolation, IsolationMode::GitWorktree);
    assert_eq!(updated.antigravity_project_id.as_deref(), Some("proj-beluga-2"));

    // 4. Clearing antigravity_project_id via set_workspace_antigravity_project_id(None) clears column.
    let cleared = store.set_workspace_antigravity_project_id("ws-beluga", None).await.unwrap();
    assert_eq!(cleared.antigravity_project_id, None);
    let set_again = store.set_workspace_antigravity_project_id("ws-beluga", Some("proj-beluga-3")).await.unwrap();
    assert_eq!(set_again.antigravity_project_id.as_deref(), Some("proj-beluga-3"));

    // 5. Consolidating duplicate-path workspaces preserves non-empty antigravity_project_id from duplicate.
    let now_str = Utc::now().to_rfc3339();
    sqlx::query(
        r#"
        INSERT INTO workspaces (id, name, root_path, description, default_isolation, antigravity_project_id, created_at, updated_at)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?)
        "#,
    ).bind("ws-lokiro-dup").bind("lokiro-dup").bind(r"d:\USERS\Desktop\home\code\coding_space\lokiro\").bind(Option::<String>::None).bind("git_worktree").bind(Some("proj-lokiro-preserved")).bind(&now_str).bind(&now_str).execute(store.pool()).await.unwrap();

    let count = store.consolidate_duplicate_path_workspaces().await.unwrap();
    assert_eq!(count, 1);
    let primary = store.get_workspace("ws-lokiro").await.unwrap();
    assert_eq!(primary.antigravity_project_id.as_deref(), Some("proj-lokiro-preserved"));
}

#[tokio::test]
async fn start_run_with_options_supersedes_overlapping_runs_preserves_in_review_and_rebinds_checkpoints() {
    use lokiro_store::{PendingWorktreeMergeRecord, RuntimeJob, RuntimeJobKind, RuntimeJobStatus, StartRunOptions};

    let store = seed_ws("ws-supersede", "/tmp/ws-supersede", &[]).await;
    reg_agent(&store, "ag-1", "ws-supersede").await;
    reg_agent(&store, "ag-2", "ws-supersede").await;

    let mut parent = make_task("p-sup", "ws-supersede", TaskStatus::Ready, IsolationMode::GitWorktree, &["src/**"]);
    parent.approval_policy = ApprovalPolicy::None;
    let mut c_done = make_task("c-done", "ws-supersede", TaskStatus::Ready, IsolationMode::GitWorktree, &["src/done.rs"]);
    c_done.parent_task_id = Some("p-sup".to_string());
    c_done.approval_policy = ApprovalPolicy::None;
    let mut c_review = make_task("c-review", "ws-supersede", TaskStatus::Ready, IsolationMode::GitWorktree, &["src/review.rs"]);
    c_review.parent_task_id = Some("p-sup".to_string());
    c_review.approval_policy = ApprovalPolicy::OnComplete;
    let mut c_stalled = make_task("c-stalled", "ws-supersede", TaskStatus::Ready, IsolationMode::GitWorktree, &["src/stalled.rs"]);
    c_stalled.parent_task_id = Some("p-sup".to_string());
    c_stalled.approval_policy = ApprovalPolicy::None;
    let mut unrelated = make_task("u-other", "ws-supersede", TaskStatus::Ready, IsolationMode::SharedLock, &["docs/**"]);
    unrelated.approval_policy = ApprovalPolicy::None;

    for t in [parent, c_done, c_review, c_stalled, unrelated] {
        store.create_task(t).await.unwrap();
    }
    for cid in ["c-done", "c-review", "c-stalled"] {
        add_edge(&store, format!("e-{cid}"), "ws-supersede".to_string(), "p-sup".to_string(), cid.to_string(), EdgeKind::HardDependency).await;
    }

    let tasks = store.list_tasks("ws-supersede", None).await.unwrap();
    let edges = store.list_edges("ws-supersede").await.unwrap();
    let plan = compile_workflow(&tasks, &edges, &["p-sup".to_string()], &compile_opts(&["p-sup"])).unwrap();
    let other_plan = compile_workflow(&tasks, &edges, &["u-other".to_string()], &compile_opts(&["u-other"])).unwrap();

    // Start overlapping Run #1 and an unrelated Run #U.
    let (run1, _, _) = store.start_run("ws-supersede", plan.clone(), "human_director").await.unwrap();
    let (run_u, _, _) = store.start_run("ws-supersede", other_plan, "human_director").await.unwrap();

    // Advance c-done -> Done (resolving leaf approval gate), c-review -> InReview (with pending approval + worktree), c-stalled -> Running (with active job + checkpoint worktree).
    store.claim_task_atomic("ws-supersede", Some(&run1.id), "c-done", "ag-1", Some(120)).await.unwrap();
    let done_h = store.submit_task_handoff("ws-supersede", Some(&run1.id), "c-done", "ag-1", "done leaf", None, false).await.unwrap();
    if let Some(aid) = done_h.approval_id.as_deref() {
        store.resolve_approval(aid, true, "human_director", Some("looks good")).await.unwrap();
    }
    assert_eq!(store.get_task("c-done").await.unwrap().status, TaskStatus::Done);

    store.claim_task_atomic("ws-supersede", Some(&run1.id), "c-review", "ag-1", Some(120)).await.unwrap();
    store.upsert_pending_worktree_merge(PendingWorktreeMergeRecord {
        run_id: run1.id.clone(), task_id: "c-review".to_string(), repo_root: "/tmp/ws-supersede".to_string(),
        worktree_path: "/tmp/ws-supersede/.lokiro/worktrees/r1/c-review".to_string(), branch: "lokiro/r1/c-review".to_string(),
        target_branch: "main".to_string(), created_at: Utc::now(),
    }).await.unwrap();
    let review_h = store.submit_task_handoff("ws-supersede", Some(&run1.id), "c-review", "ag-1", "review leaf", None, true).await.unwrap();
    let review_approval_id = review_h.approval_id.expect("pending approval");

    store.claim_task_atomic("ws-supersede", Some(&run1.id), "c-stalled", "ag-2", Some(120)).await.unwrap();
    store.upsert_pending_worktree_merge(PendingWorktreeMergeRecord {
        run_id: run1.id.clone(), task_id: "c-stalled".to_string(), repo_root: "/tmp/ws-supersede".to_string(),
        worktree_path: "/tmp/ws-supersede/.lokiro/worktrees/r1/c-stalled".to_string(), branch: "lokiro/r1/c-stalled".to_string(),
        target_branch: "main".to_string(), created_at: Utc::now(),
    }).await.unwrap();
    store.create_runtime_job(RuntimeJob {
        id: String::new(), workspace_id: "ws-supersede".to_string(), run_id: Some(run1.id.clone()), task_id: "c-stalled".to_string(),
        job_kind: RuntimeJobKind::Step, status: RuntimeJobStatus::Running, provider: Some(AgentProvider::Antigravity),
        transport: Some(AgentTransport::AntigravityConversation), agent_id: Some("ag-2".to_string()),
        conversation_id: Some("conv-stalled-1".to_string()), model: None, effort: None, attempt_count: 1, last_error: None,
        payload_json: json!({}), started_at: Utc::now(), updated_at: Utc::now(), finished_at: None,
    }).await.unwrap();
    store.create_runtime_job(RuntimeJob {
        id: String::new(), workspace_id: "ws-supersede".to_string(), run_id: Some(run1.id.clone()), task_id: "p-sup".to_string(),
        job_kind: RuntimeJobKind::Decompose, status: RuntimeJobStatus::Running, provider: Some(AgentProvider::Antigravity),
        transport: Some(AgentTransport::AntigravityConversation), agent_id: None,
        conversation_id: Some("conv-dec-stalled".to_string()), model: None, effort: None, attempt_count: 1, last_error: None,
        payload_json: json!({}), started_at: Utc::now(), updated_at: Utc::now(), finished_at: None,
    }).await.unwrap();

    // Start Run #2 with resume_from_checkpoint + supersede_active_runs.
    let res2 = store.start_run_with_options("ws-supersede", plan, "human_director", StartRunOptions { resume_from_checkpoint: true, supersede_active_runs: true, ..Default::default() }).await.unwrap();
    assert_eq!(res2.superseded_run_ids, vec![run1.id.clone()]);
    assert_eq!(store.get_run(&run1.id).await.unwrap().status, RunStatus::Cancelled);
    assert_eq!(store.get_run(&run_u.id).await.unwrap().status, RunStatus::Running, "non-overlapping run must stay Running");

    // Stale active runtime_jobs must be cancelled so Run #2 is never blocked by 409 Conflict.
    assert!(!store.has_active_runtime_job_for_task("p-sup", RuntimeJobKind::Decompose).await.unwrap());
    assert!(!store.has_active_runtime_job_for_task("c-stalled", RuntimeJobKind::Step).await.unwrap());
    let latest_job = store.find_latest_runtime_job_for_task("ws-supersede", "c-stalled", Some(RuntimeJobKind::Step)).await.unwrap().expect("latest job");
    assert_eq!(latest_job.conversation_id.as_deref(), Some("conv-stalled-1"));
    assert_eq!(latest_job.status, RuntimeJobStatus::Cancelled);

    // c-done stays Done, c-review stays InReview with its approval re-linked to run2, c-stalled resets to Ready while preserving its pending worktree checkpoint!
    let step_done = res2.steps.iter().find(|s| s.task_id == "c-done").unwrap();
    let step_review = res2.steps.iter().find(|s| s.task_id == "c-review").unwrap();
    let step_stalled = res2.steps.iter().find(|s| s.task_id == "c-stalled").unwrap();
    assert_eq!(step_done.status, TaskStatus::Done);
    assert_eq!(step_review.status, TaskStatus::InReview);
    assert_eq!(step_stalled.status, TaskStatus::Ready);

    let approval = store.get_approval(&review_approval_id).await.unwrap();
    assert_eq!(approval.status, ApprovalStatus::Pending);
    assert_eq!(approval.run_id.as_deref(), Some(res2.run.id.as_str()));

    let review_wt = store.find_latest_pending_worktree_for_task("c-review").await.unwrap().expect("review wt rebound");
    assert_eq!(review_wt.run_id, res2.run.id);

    let stalled_wt = store.find_latest_pending_worktree_for_task("c-stalled").await.unwrap().expect("stalled wt preserved");
    assert_eq!(stalled_wt.run_id, run1.id);
    let rebound = store.rebind_pending_worktree_merge(&run1.id, &res2.run.id, "c-stalled").await.unwrap().expect("rebound");
    assert_eq!(rebound.run_id, res2.run.id);
    assert_eq!(rebound.branch, "lokiro/r1/c-stalled");
}

#[tokio::test]
async fn reopen_run_for_resume_reopens_failed_and_cancelled_runs_preserving_done_steps() {
    use lokiro_store::{RunDispatchMode, RunRuntimeState, RuntimeJob, RuntimeJobKind, RuntimeJobStatus};

    let store = seed_ws("ws-reopen", "/tmp/ws-reopen", &[]).await;
    reg_agent(&store, "ag-r1", "ws-reopen").await;
    reg_agent(&store, "ag-r2", "ws-reopen").await;

    let mut parent = make_task("p-reopen", "ws-reopen", TaskStatus::Ready, IsolationMode::SharedLock, &["src/p.rs"]);
    parent.approval_policy = ApprovalPolicy::None;
    let mut c1 = make_task("c1-reopen", "ws-reopen", TaskStatus::Ready, IsolationMode::SharedLock, &["src/c1.rs"]);
    c1.parent_task_id = Some("p-reopen".to_string());
    c1.approval_policy = ApprovalPolicy::None;
    let mut c2 = make_task("c2-reopen", "ws-reopen", TaskStatus::Ready, IsolationMode::SharedLock, &["src/c2.rs"]);
    c2.parent_task_id = Some("p-reopen".to_string());
    c2.approval_policy = ApprovalPolicy::None;

    for t in [parent, c1, c2] { store.create_task(t).await.unwrap(); }
    for cid in ["c1-reopen", "c2-reopen"] {
        add_edge(&store, format!("er-{cid}"), "ws-reopen".to_string(), "p-reopen".to_string(), cid.to_string(), EdgeKind::HardDependency).await;
    }

    let tasks = store.list_tasks("ws-reopen", None).await.unwrap();
    let edges = store.list_edges("ws-reopen").await.unwrap();
    let plan = compile_workflow(&tasks, &edges, &["p-reopen".to_string()], &compile_opts(&["p-reopen"])).unwrap();
    let (run, _, _) = store.start_run("ws-reopen", plan, "human_director").await.unwrap();

    store.upsert_run_runtime_state(RunRuntimeState {
        run_id: run.id.clone(), workspace_id: "ws-reopen".to_string(), dispatch_mode: RunDispatchMode::Live,
        decomposing: false, override_provider: None, override_model: None, override_effort: None,
        recovery_attempts: 2, last_error: Some("stalled".to_string()), updated_at: Utc::now(),
    }).await.unwrap();

    // Complete c1-reopen (resolving leaf approval gate), fail c2-reopen -> run transitions to Failed.
    store.claim_task_atomic("ws-reopen", Some(&run.id), "c1-reopen", "ag-r1", Some(120)).await.unwrap();
    let c1_h = store.submit_task_handoff("ws-reopen", Some(&run.id), "c1-reopen", "ag-r1", "c1 done", None, false).await.unwrap();
    if let Some(aid) = c1_h.approval_id.as_deref() {
        store.resolve_approval(aid, true, "human_director", Some("approved")).await.unwrap();
    }
    assert_eq!(store.get_task("c1-reopen").await.unwrap().status, TaskStatus::Done);

    store.claim_task_atomic("ws-reopen", Some(&run.id), "c2-reopen", "ag-r2", Some(120)).await.unwrap();
    store.create_runtime_job(RuntimeJob {
        id: String::new(), workspace_id: "ws-reopen".to_string(), run_id: Some(run.id.clone()), task_id: "c2-reopen".to_string(),
        job_kind: RuntimeJobKind::Step, status: RuntimeJobStatus::Running, provider: Some(AgentProvider::Antigravity),
        transport: Some(AgentTransport::AntigravityConversation), agent_id: Some("ag-r2".to_string()),
        conversation_id: None, model: None, effort: None, attempt_count: 1, last_error: None,
        payload_json: json!({}), started_at: Utc::now(), updated_at: Utc::now(), finished_at: None,
    }).await.unwrap();
    store.release_or_fail_task("ws-reopen", Some(&run.id), "c2-reopen", "ag-r2", true, "worker stalled").await.unwrap();
    let failed_run = store.advance_run(&run.id).await.unwrap();
    assert_eq!(failed_run.status, RunStatus::Failed);
    assert!(failed_run.finished_at.is_some());

    // Reopen Failed run -> status Running, finished_at NULL, recovery_attempts = 0, c1 stays Done, c2 becomes Ready, parent stays Blocked.
    let reopened = store.reopen_run_for_resume(&run.id, "human_director").await.unwrap();
    assert_eq!(reopened.status, RunStatus::Running);
    assert!(reopened.finished_at.is_none());
    assert_eq!(store.get_run_runtime_state(&run.id).await.unwrap().unwrap().recovery_attempts, 0);
    assert!(!store.has_active_runtime_job_for_task("c2-reopen", RuntimeJobKind::Step).await.unwrap());

    let steps = store.list_run_steps(&run.id).await.unwrap();
    assert_eq!(steps.iter().find(|s| s.task_id == "c1-reopen").unwrap().status, TaskStatus::Done);
    assert_eq!(steps.iter().find(|s| s.task_id == "c2-reopen").unwrap().status, TaskStatus::Ready);
    assert_eq!(steps.iter().find(|s| s.task_id == "p-reopen").unwrap().status, TaskStatus::Blocked);

    // Also test cancelling and reopening a Cancelled run.
    let cancelled = store.update_run_status(&run.id, RunStatus::Cancelled, "human_director").await.unwrap();
    assert_eq!(cancelled.status, RunStatus::Cancelled);
    let reopened2 = store.reopen_run_for_resume(&run.id, "human_director").await.unwrap();
    assert_eq!(reopened2.status, RunStatus::Running);
    assert!(reopened2.finished_at.is_none());

    // Complete c2 and parent -> run completes, and reopening a Completed run is rejected with Conflict.
    store.claim_task_atomic("ws-reopen", Some(&run.id), "c2-reopen", "ag-r2", Some(120)).await.unwrap();
    let c2_h = store.submit_task_handoff("ws-reopen", Some(&run.id), "c2-reopen", "ag-r2", "c2 done", None, false).await.unwrap();
    if let Some(aid) = c2_h.approval_id.as_deref() {
        store.resolve_approval(aid, true, "human_director", Some("approved")).await.unwrap();
    }
    store.advance_run(&run.id).await.unwrap();
    store.claim_task_atomic("ws-reopen", Some(&run.id), "p-reopen", "ag-r1", Some(120)).await.unwrap();
    let p_h = store.submit_task_handoff("ws-reopen", Some(&run.id), "p-reopen", "ag-r1", "parent done", None, false).await.unwrap();
    if let Some(aid) = p_h.approval_id.as_deref() {
        store.resolve_approval(aid, true, "human_director", Some("approved")).await.unwrap();
    }
    let completed = store.advance_run(&run.id).await.unwrap();
    assert_eq!(completed.status, RunStatus::Completed);

    let err = store.reopen_run_for_resume(&run.id, "human_director").await.unwrap_err();
    assert!(matches!(err, LokiroError::Conflict(_)));
}

#[tokio::test]
async fn migration_0011_exec_efficiency_indexes_and_explain_query_plan() {
    let store = Store::in_memory().await.unwrap();

    let expected_indexes = vec![
        "idx_agents_current_task",
        "idx_approvals_run_kind_status",
        "idx_approvals_task_kind_status",
        "idx_file_leases_run_released",
        "idx_file_leases_task_released",
        "idx_pending_worktree_merges_task_created",
        "idx_run_steps_task",
        "idx_runtime_jobs_ws_task_kind_updated",
        "idx_tasks_ws_parent",
        "idx_workflow_runs_status",
        "idx_workflow_runs_ws_status",
    ];
    let index_names: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'index' AND name IN (
            'idx_tasks_ws_parent', 'idx_run_steps_task',
            'idx_file_leases_task_released', 'idx_file_leases_run_released',
            'idx_agents_current_task',
            'idx_approvals_task_kind_status', 'idx_approvals_run_kind_status',
            'idx_pending_worktree_merges_task_created',
            'idx_workflow_runs_status', 'idx_workflow_runs_ws_status',
            'idx_runtime_jobs_ws_task_kind_updated'
        ) ORDER BY name",
    ).fetch_all(store.pool()).await.unwrap();
    assert_eq!(index_names, expected_indexes);

    let explain = |sql: &str| {
        let pool = store.pool().clone();
        let query = format!("EXPLAIN QUERY PLAN {sql}");
        async move {
            let rows = sqlx::query(&query).fetch_all(&pool).await.unwrap();
            rows.iter().map(|r| r.get::<String, _>("detail")).collect::<Vec<_>>().join(" | ")
        }
    };

    let plan_children = explain("SELECT COUNT(*) FROM tasks WHERE workspace_id = 'ws-1' AND parent_task_id = 'p-1'").await;
    assert!(plan_children.contains("idx_tasks_ws_parent"), "expected idx_tasks_ws_parent: {plan_children}");

    let plan_non_null_parent = explain("SELECT id, parent_task_id FROM tasks WHERE workspace_id = 'ws-1' AND status <> 'cancelled' AND parent_task_id IS NOT NULL").await;
    assert!(plan_non_null_parent.contains("idx_tasks_ws_parent"), "expected idx_tasks_ws_parent: {plan_non_null_parent}");

    let plan_handoffs = explain(
        "SELECT rs.task_id, rs.handoff_summary, rs.diff_summary FROM run_steps rs CROSS JOIN workflow_runs wr ON wr.id = rs.run_id WHERE rs.task_id IN ('t-1', 't-2') AND wr.workspace_id = 'ws-1' AND (rs.handoff_summary IS NOT NULL OR rs.diff_summary IS NOT NULL) ORDER BY COALESCE(rs.finished_at, rs.started_at, wr.created_at) DESC, rs.id DESC",
    ).await;
    assert!(plan_handoffs.contains("idx_run_steps_task"), "expected idx_run_steps_task: {plan_handoffs}");

    let plan_lease_task = explain("SELECT id FROM file_leases WHERE task_id = 't-1' AND released_at IS NULL").await;
    assert!(plan_lease_task.contains("idx_file_leases_task_released"), "expected idx_file_leases_task_released: {plan_lease_task}");

    let plan_lease_run = explain("SELECT id FROM file_leases WHERE run_id = 'r-1' AND released_at IS NULL").await;
    assert!(plan_lease_run.contains("idx_file_leases_run_released"), "expected idx_file_leases_run_released: {plan_lease_run}");

    let plan_agent_task = explain("SELECT id FROM agents WHERE current_task_id = 't-1'").await;
    assert!(plan_agent_task.contains("idx_agents_current_task"), "expected idx_agents_current_task: {plan_agent_task}");

    let plan_approvals_task = explain("SELECT COUNT(*) FROM approvals WHERE task_id = 't-1' AND kind = 'task_completion' AND status = 'pending'").await;
    assert!(plan_approvals_task.contains("idx_approvals_task_kind_status"), "expected idx_approvals_task_kind_status: {plan_approvals_task}");

    let plan_approvals_run = explain("SELECT task_id FROM approvals WHERE run_id = 'r-1' AND kind = 'file_conflict_override' AND status = 'pending'").await;
    assert!(plan_approvals_run.contains("idx_approvals_run_kind_status"), "expected idx_approvals_run_kind_status: {plan_approvals_run}");

    let plan_pending_wt = explain("SELECT * FROM pending_worktree_merges WHERE task_id = 't-1' ORDER BY created_at DESC LIMIT 1").await;
    assert!(plan_pending_wt.contains("idx_pending_worktree_merges_task_created"), "expected idx_pending_worktree_merges_task_created: {plan_pending_wt}");
    assert!(!plan_pending_wt.contains("TEMP B-TREE"), "unexpected TEMP B-TREE for pending_worktree_merges: {plan_pending_wt}");

    let plan_active_runs = explain("SELECT * FROM workflow_runs WHERE status IN ('running', 'waiting_approval') ORDER BY created_at ASC").await;
    assert!(plan_active_runs.contains("idx_workflow_runs_status"), "expected idx_workflow_runs_status: {plan_active_runs}");

    let plan_ws_active_runs = explain("SELECT * FROM workflow_runs WHERE workspace_id = 'ws-1' AND id != 'r-new' AND status IN ('running', 'waiting_approval', 'paused')").await;
    assert!(plan_ws_active_runs.contains("idx_workflow_runs_ws_status"), "expected idx_workflow_runs_ws_status: {plan_ws_active_runs}");

    let plan_latest_job_typed = explain("SELECT * FROM runtime_jobs WHERE workspace_id = 'ws-1' AND task_id = 't-1' AND job_kind = 'step' ORDER BY updated_at DESC, started_at DESC LIMIT 1").await;
    assert!(plan_latest_job_typed.contains("idx_runtime_jobs_ws_task_kind_updated"), "expected idx_runtime_jobs_ws_task_kind_updated: {plan_latest_job_typed}");
    assert!(!plan_latest_job_typed.contains("TEMP B-TREE"), "unexpected TEMP B-TREE for latest runtime job: {plan_latest_job_typed}");

    let plan_latest_job_any = explain("SELECT * FROM runtime_jobs WHERE workspace_id = 'ws-1' AND task_id = 't-1' ORDER BY updated_at DESC, started_at DESC LIMIT 1").await;
    assert!(plan_latest_job_any.contains("idx_runtime_jobs_ws_task_kind_updated"), "expected idx_runtime_jobs_ws_task_kind_updated: {plan_latest_job_any}");

    // Verify tuned SQLite pool pragmas on a file-backed DB.
    let tmp_dir = std::env::temp_dir().join(format!("lokiro-store-pragmas-{}", uuid::Uuid::new_v4()));
    let db_path = tmp_dir.join("tuned.db");
    let file_store = Store::connect_path(&db_path).await.unwrap();
    let cache_size: i64 = sqlx::query_scalar("PRAGMA cache_size").fetch_one(file_store.pool()).await.unwrap();
    let temp_store: i64 = sqlx::query_scalar("PRAGMA temp_store").fetch_one(file_store.pool()).await.unwrap();
    let journal_mode: String = sqlx::query_scalar("PRAGMA journal_mode").fetch_one(file_store.pool()).await.unwrap();
    assert_eq!(cache_size, -2048);
    assert_eq!(temp_store, 2, "temp_store=MEMORY should report 2");
    assert_eq!(journal_mode.to_lowercase(), "wal");
    file_store.pool().close().await;
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn advance_run_with_unlocked_multi_hop_transitive_propagation() {
    let store = seed_ws("ws-mhop", "/tmp/ws-mhop", &[]).await;
    reg_agent(&store, "ag-mhop", "ws-mhop").await;

    for tid in ["t1", "t2", "t3", "t4"] {
        let mut t = make_task(tid, "ws-mhop", TaskStatus::Ready, IsolationMode::SharedLock, &[&format!("src/{tid}.rs")]);
        t.approval_policy = ApprovalPolicy::None;
        store.create_task(t).await.unwrap();
    }
    // Dependency chain: t4 depends on t3 -> t3 depends on t2 -> t2 depends on t1.
    add_edge(&store, "e-43", "ws-mhop", "t4", "t3", EdgeKind::HardDependency).await;
    add_edge(&store, "e-32", "ws-mhop", "t3", "t2", EdgeKind::HardDependency).await;
    add_edge(&store, "e-21", "ws-mhop", "t2", "t1", EdgeKind::HardDependency).await;

    let tasks = store.list_tasks("ws-mhop", None).await.unwrap();
    let edges = store.list_edges("ws-mhop").await.unwrap();
    let plan = compile_workflow(&tasks, &edges, &["t4".to_string()], &compile_opts(&["t4"])).unwrap();
    let (run, _, _) = store.start_run("ws-mhop", plan, "human_director").await.unwrap();

    // Mark t1 done directly on run_steps and t2=done, t3=cancelled on tasks while their run_steps remain blocked.
    sqlx::query("UPDATE run_steps SET status = 'done' WHERE run_id = ? AND task_id = 't1'").bind(&run.id).execute(store.pool()).await.unwrap();
    sqlx::query("UPDATE tasks SET status = 'done' WHERE id IN ('t1', 't2')").execute(store.pool()).await.unwrap();
    sqlx::query("UPDATE tasks SET status = 'cancelled' WHERE id = 't3'").execute(store.pool()).await.unwrap();

    // A single advance_run_with_unlocked call must propagate t1(Done) -> t2(Done) -> t3(Cancelled) -> t4(Ready).
    let (updated_run, newly_unlocked) = store.advance_run_with_unlocked(&run.id).await.unwrap();
    assert_eq!(updated_run.status, RunStatus::Running);
    assert_eq!(newly_unlocked, vec!["t4".to_string()]);

    let steps = store.list_run_steps(&run.id).await.unwrap();
    let status_of = |tid: &str| steps.iter().find(|s| s.task_id == tid).unwrap().status;
    assert_eq!(status_of("t1"), TaskStatus::Done);
    assert_eq!(status_of("t2"), TaskStatus::Done);
    assert_eq!(status_of("t3"), TaskStatus::Cancelled);
    assert_eq!(status_of("t4"), TaskStatus::Ready);
    assert_eq!(store.get_task("t4").await.unwrap().status, TaskStatus::Ready);

    // Now test multi-hop propagation all the way to RunStatus::Completed in one call.
    sqlx::query("UPDATE run_steps SET status = 'blocked' WHERE run_id = ? AND task_id IN ('t2', 't3', 't4')").bind(&run.id).execute(store.pool()).await.unwrap();
    sqlx::query("UPDATE tasks SET status = 'done' WHERE id = 't4'").execute(store.pool()).await.unwrap();
    let (completed_run, unlocked2) = store.advance_run_with_unlocked(&run.id).await.unwrap();
    assert_eq!(completed_run.status, RunStatus::Completed);
    assert!(unlocked2.is_empty());
    let final_steps = store.list_run_steps(&run.id).await.unwrap();
    assert!(final_steps.iter().all(|s| matches!(s.status, TaskStatus::Done | TaskStatus::Cancelled)));
}

#[tokio::test]
async fn latest_task_handoffs_targeted_multi_run_and_large_batch() {
    let store = seed_ws("ws-h1", "/tmp/ws-h1", &[]).await;
    store.create_workspace(make_workspace("ws-h2", "/tmp/ws-h2")).await.unwrap();

    // Seed 430 tasks (> SQLITE_IN_CHUNK_SIZE=400) in ws-h1 to exercise chunked IN (...) queries.
    let now = Utc::now();
    let mut all_ids = Vec::with_capacity(430);
    for i in 0..430 {
        let tid = format!("th-{i:03}");
        all_ids.push(tid.clone());
        let t = make_task(&tid, "ws-h1", TaskStatus::Ready, IsolationMode::SharedLock, &[]);
        store.create_task(t).await.unwrap();
    }
    let other_ws_task = make_task("th-other-ws", "ws-h2", TaskStatus::Ready, IsolationMode::SharedLock, &[]);
    store.create_task(other_ws_task).await.unwrap();

    // Insert 2 historical runs in ws-h1 and 1 in ws-h2 directly to test ordering across multiple runs.
    let t_old = (now - chrono::Duration::seconds(60)).to_rfc3339();
    let t_new = now.to_rfc3339();
    let empty_plan = "{}";
    for (rid, ws, created) in [("run-old", "ws-h1", &t_old), ("run-new", "ws-h1", &t_new), ("run-ws2", "ws-h2", &t_new)] {
        sqlx::query(
            "INSERT INTO workflow_runs (id, workspace_id, plan_hash, compiled_plan_json, status, triggered_by, started_at, finished_at, created_at) VALUES (?, ?, 'h', ?, 'completed', 'test', ?, ?, ?)",
        ).bind(rid).bind(ws).bind(empty_plan).bind(created).bind(created).bind(created).execute(store.pool()).await.unwrap();
    }

    // th-000 has older handoff in run-old and newer handoff in run-new -> must return run-new.
    sqlx::query(
        "INSERT INTO run_steps (id, run_id, task_id, status, handoff_summary, diff_summary, finished_at) VALUES ('s-old-0', 'run-old', 'th-000', 'done', 'old summary', 'old diff', ?)",
    ).bind(&t_old).execute(store.pool()).await.unwrap();
    sqlx::query(
        "INSERT INTO run_steps (id, run_id, task_id, status, handoff_summary, diff_summary, finished_at) VALUES ('s-new-0', 'run-new', 'th-000', 'done', 'new summary', 'new diff', ?)",
    ).bind(&t_new).execute(store.pool()).await.unwrap();

    // th-425 lives in the 2nd chunk (> 400) and only has diff_summary.
    sqlx::query(
        "INSERT INTO run_steps (id, run_id, task_id, status, handoff_summary, diff_summary, finished_at) VALUES ('s-new-425', 'run-new', 'th-425', 'done', NULL, 'chunk2 diff', ?)",
    ).bind(&t_new).execute(store.pool()).await.unwrap();

    // th-010 has neither handoff nor diff -> must be excluded.
    sqlx::query(
        "INSERT INTO run_steps (id, run_id, task_id, status, handoff_summary, diff_summary, finished_at) VALUES ('s-empty-10', 'run-new', 'th-010', 'done', NULL, NULL, ?)",
    ).bind(&t_new).execute(store.pool()).await.unwrap();

    // th-other-ws belongs to ws-h2 -> must not leak into ws-h1 query.
    sqlx::query(
        "INSERT INTO run_steps (id, run_id, task_id, status, handoff_summary, diff_summary, finished_at) VALUES ('s-ws2', 'run-ws2', 'th-other-ws', 'done', 'ws2 summary', NULL, ?)",
    ).bind(&t_new).execute(store.pool()).await.unwrap();

    // Query with duplicates + cross-workspace id + >400 ids.
    let mut query_ids = all_ids.clone();
    query_ids.push("th-000".to_string());
    query_ids.push("th-other-ws".to_string());

    let map = store.latest_task_handoffs("ws-h1", &query_ids).await.unwrap();
    assert_eq!(map.len(), 2);
    assert_eq!(map.get("th-000"), Some(&(Some("new summary".to_string()), Some("new diff".to_string()))));
    assert_eq!(map.get("th-425"), Some(&(None, Some("chunk2 diff".to_string()))));
    assert!(!map.contains_key("th-010"));
    assert!(!map.contains_key("th-other-ws"));
}

#[tokio::test]
async fn report_task_progress_running_fast_path_skips_redundant_transition() {
    let store = seed_ws("ws-prog", "/tmp/ws-prog", &[]).await;
    reg_agent(&store, "ag-prog", "ws-prog").await;

    let mut t = make_task("t-prog", "ws-prog", TaskStatus::Ready, IsolationMode::SharedLock, &["src/p.rs"]);
    t.approval_policy = ApprovalPolicy::None;
    store.create_task(t).await.unwrap();

    let tasks = store.list_tasks("ws-prog", None).await.unwrap();
    let plan = compile_workflow(&tasks, &[], &["t-prog".to_string()], &compile_opts(&["t-prog"])).unwrap();
    let (run, _, _) = store.start_run("ws-prog", plan, "human_director").await.unwrap();

    let claimed = store.claim_task_atomic("ws-prog", Some(&run.id), "t-prog", "ag-prog", Some(120)).await.unwrap();
    assert_eq!(claimed.task.status, TaskStatus::Claimed);
    let claimed_version = claimed.task.version;

    // First progress call transitions Claimed -> Running and increments task version.
    let ev1 = store.report_task_progress("ws-prog", Some(&run.id), "t-prog", "ag-prog", Some(10), "started").await.unwrap();
    assert_eq!(ev1.payload.get("transitioned_to_running").and_then(|v| v.as_bool()), Some(true));
    let after_first = store.get_task("t-prog").await.unwrap();
    assert_eq!(after_first.status, TaskStatus::Running);
    assert_eq!(after_first.version, claimed_version + 1);

    // Subsequent progress calls in Running state take the fast path: no status/version mutation on tasks,
    // while still recording task.progress audit events and updating agent heartbeat.
    let ev2 = store.report_task_progress("ws-prog", Some(&run.id), "t-prog", "ag-prog", Some(50), "halfway").await.unwrap();
    assert!(ev2.payload.get("transitioned_to_running").is_none());
    assert_eq!(ev2.payload.get("percent").and_then(|v| v.as_u64()), Some(50));
    let after_second = store.get_task("t-prog").await.unwrap();
    assert_eq!(after_second.status, TaskStatus::Running);
    assert_eq!(after_second.version, after_first.version, "running fast path must skip redundant task UPDATE");
}

#[tokio::test]
async fn run_mode_migration_workspace_persistence_and_run_mode_transitions() {
    use lokiro_store::StartRunOptions;

    let store = Store::in_memory().await.unwrap();

    // 1. Workspace created with explicit Turbo default_run_mode persists and updates cleanly.
    let mut ws = make_workspace("ws-rm", "/tmp/ws-rm");
    ws.default_run_mode = RunMode::Turbo;
    let created = store.create_workspace(ws).await.unwrap();
    assert_eq!(created.default_run_mode, RunMode::Turbo);
    assert_eq!(store.get_workspace("ws-rm").await.unwrap().default_run_mode, RunMode::Turbo);

    let patched = store
        .update_workspace("ws-rm", WorkspaceUpdatePatch { default_run_mode: Some(RunMode::Default), ..Default::default() })
        .await
        .unwrap();
    assert_eq!(patched.default_run_mode, RunMode::Default);

    // 2. resolve_or_create_workspace_by_path_with_mode persists default_run_mode on creation.
    let (resolved_ws, was_created) = store
        .resolve_or_create_workspace_by_path_with_mode("/tmp/ws-rm-resolved", Some("RM Resolved"), None, None, Some(RunMode::Turbo))
        .await
        .unwrap();
    assert!(was_created);
    assert_eq!(resolved_ws.default_run_mode, RunMode::Turbo);
    assert_eq!(store.get_workspace(&resolved_ws.id).await.unwrap().default_run_mode, RunMode::Turbo);

    // 3. start_run_with_options persists run_mode and writes it into run.started audit event.
    let t = make_task("t-rm", "ws-rm", TaskStatus::Ready, IsolationMode::SharedLock, &["src/rm.rs"]);
    store.create_task(t).await.unwrap();
    let tasks = store.list_tasks("ws-rm", None).await.unwrap();
    let plan = compile_workflow(&tasks, &[], &["t-rm".to_string()], &compile_opts(&["t-rm"])).unwrap();

    let started = store
        .start_run_with_options(
            "ws-rm",
            plan,
            "human_director",
            StartRunOptions { resume_from_checkpoint: false, supersede_active_runs: true, run_mode: RunMode::Turbo, ..Default::default() },
        )
        .await
        .unwrap();
    assert_eq!(started.run.run_mode, RunMode::Turbo);
    assert_eq!(store.get_run(&started.run.id).await.unwrap().run_mode, RunMode::Turbo);

    let events = store.list_timeline("ws-rm", Some(&started.run.id), None, None, Some(50)).await.unwrap();
    let started_ev = events.iter().find(|e| e.event_type == "run.started").expect("run.started audit event");
    assert_eq!(started_ev.payload["run_mode"], "turbo");

    // 4. update_run_mode updates workflow_runs.run_mode and emits run.mode_changed.
    let switched = store.update_run_mode(&started.run.id, RunMode::Default, "reviewer_1").await.unwrap();
    assert_eq!(switched.run_mode, RunMode::Default);
    let events2 = store.list_timeline("ws-rm", Some(&started.run.id), None, Some("run.mode_changed"), Some(10)).await.unwrap();
    assert_eq!(events2.len(), 1);
    assert_eq!(events2[0].actor, "reviewer_1");
    assert_eq!(events2[0].payload["run_mode"], "default");
    assert_eq!(events2[0].payload["previous_run_mode"], "turbo");

    // 5. Terminal runs reject update_run_mode with Conflict.
    store.update_run_status(&started.run.id, RunStatus::Completed, "human_director").await.unwrap();
    let err = store.update_run_mode(&started.run.id, RunMode::Turbo, "human_director").await.unwrap_err();
    assert!(matches!(err, LokiroError::Conflict(_)));

    // 6. SQLite CHECK constraint rejects invalid run_mode strings.
    let bad_insert = sqlx::query("UPDATE workspaces SET default_run_mode = 'invalid' WHERE id = 'ws-rm'")
        .execute(store.pool())
        .await;
    assert!(bad_insert.is_err(), "CHECK constraint must reject invalid default_run_mode");
}

#[tokio::test]
async fn todo_items_crud_lifecycle_filtering_audit_and_workspace_fk_set_null() {
    use lokiro_core::todo::{TodoItem, TodoPriority, TodoStatus};
    use lokiro_store::{TodoListFilter, TodoUpdatePatch};

    let store = Store::in_memory().await.unwrap();
    let now = Utc::now();

    // 1. Global todo (workspace_id = None) works cleanly even with zero workspaces in DB.
    let global_todo = store
        .create_todo(TodoItem {
            id: "todo-global-1".to_string(),
            workspace_id: None,
            title: "Check nightly backups".to_string(),
            description: "Verify S3 snapshots".to_string(),
            source: "event".to_string(),
            status: TodoStatus::Pending,
            priority: TodoPriority::P1,
            scheduled_at: None,
            cron_expr: None,
            preferred_provider: Some(AgentProvider::Mock),
            result_summary: None,
            result_payload: json!({}),
            last_error: None,
            linked_task_id: None,
            linked_run_id: None,
            metadata: json!({ "event_payload": { "bucket": "prod-backups" }, "auto_run": false }),
            created_at: now,
            updated_at: now,
            executed_at: None,
            completed_at: None,
        })
        .await
        .unwrap();
    assert_eq!(global_todo.workspace_id, None);
    assert_eq!(global_todo.status, TodoStatus::Pending);

    // 2. Workspace-bound todo emits audit events and broadcasts over audit channel.
    let ws = make_workspace("ws-todo", "/tmp/ws-todo");
    store.create_workspace(ws).await.unwrap();
    let mut audit_rx = store.subscribe_audit();

    let bound_todo = store
        .create_todo(TodoItem {
            id: "todo-ws-1".to_string(),
            workspace_id: Some("ws-todo".to_string()),
            title: "Investigate webhook 500".to_string(),
            description: "Stripe webhook returned 500".to_string(),
            source: "webhook".to_string(),
            status: TodoStatus::Pending,
            priority: TodoPriority::P0,
            scheduled_at: Some(now),
            cron_expr: Some("*/15 * * * *".to_string()),
            preferred_provider: Some(AgentProvider::Mock),
            result_summary: None,
            result_payload: json!({}),
            last_error: None,
            linked_task_id: None,
            linked_run_id: None,
            metadata: json!({
                "event_payload": { "endpoint": "/hooks/stripe", "status": 500 },
                "auto_run": true,
                "model": "mock-fast",
                "effort": "low"
            }),
            created_at: now,
            updated_at: now,
            executed_at: None,
            completed_at: None,
        })
        .await
        .unwrap();
    assert_eq!(bound_todo.workspace_id.as_deref(), Some("ws-todo"));
    assert_eq!(bound_todo.priority, TodoPriority::P0);
    let created_ev = audit_rx.try_recv().unwrap();
    assert_eq!(created_ev.event_type, "todo.created");
    assert_eq!(created_ev.workspace_id, "ws-todo");
    assert_eq!(created_ev.payload["todo_id"], "todo-ws-1");

    // 3. Filtering & priority ordering (P0 ahead of P1).
    let all = store.list_todos(TodoListFilter::default()).await.unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].id, "todo-ws-1");
    assert_eq!(all[1].id, "todo-global-1");

    let ws_only = store
        .list_todos(TodoListFilter {
            workspace_id: Some("ws-todo".to_string()),
            priority: Some(TodoPriority::P0),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(ws_only.len(), 1);
    assert_eq!(ws_only[0].id, "todo-ws-1");

    // 4. Lifecycle transitions: queued -> running -> completed, plus failed & cancelled.
    let queued = store
        .mark_todo_queued("todo-ws-1", None, None, None)
        .await
        .unwrap();
    assert_eq!(queued.status, TodoStatus::Queued);

    let running = store
        .update_todo(
            "todo-ws-1",
            TodoUpdatePatch {
                status: Some(TodoStatus::Running),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(running.status, TodoStatus::Running);
    assert!(running.executed_at.is_some());

    let completed = store
        .update_todo(
            "todo-ws-1",
            TodoUpdatePatch {
                status: Some(TodoStatus::Completed),
                result_summary: Some(Some("Replayed webhook successfully; schema mismatch fixed.".to_string())),
                result_payload: Some(json!({ "status": "ok", "replayed": true, "conversation_id": "conv-todo-ws-1" })),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(completed.status, TodoStatus::Completed);
    assert_eq!(
        completed.result_summary.as_deref(),
        Some("Replayed webhook successfully; schema mismatch fixed.")
    );
    assert_eq!(completed.result_payload["replayed"], true);
    assert!(completed.completed_at.is_some());

    // Completed todos cannot be cancelled.
    let cancel_err = store.cancel_todo("todo-ws-1", Some("too late")).await;
    assert!(matches!(cancel_err, Err(LokiroError::Conflict(_))));

    // Fail and then cancel global_todo.
    let failed = store
        .update_todo(
            "todo-global-1",
            TodoUpdatePatch {
                status: Some(TodoStatus::Failed),
                last_error: Some(Some("timeout connecting to backup bucket".to_string())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(failed.status, TodoStatus::Failed);
    assert_eq!(failed.last_error.as_deref(), Some("timeout connecting to backup bucket"));

    let cancelled = store
        .cancel_todo("todo-global-1", Some("no longer needed"))
        .await
        .unwrap();
    assert_eq!(cancelled.status, TodoStatus::Cancelled);

    // Update & delete check.
    let updated = store
        .update_todo(
            "todo-global-1",
            TodoUpdatePatch {
                title: Some("Check nightly backups (archived)".to_string()),
                priority: Some(TodoPriority::P3),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(updated.title, "Check nightly backups (archived)");
    assert_eq!(updated.priority, TodoPriority::P3);

    store.delete_todo("todo-global-1").await.unwrap();
    assert!(matches!(store.get_todo("todo-global-1").await, Err(LokiroError::NotFound(_))));

    // 5. Deleting workspace sets todo_items.workspace_id to NULL (ON DELETE SET NULL).
    sqlx::query("DELETE FROM workspaces WHERE id = 'ws-todo'")
        .execute(store.pool())
        .await
        .unwrap();
    let orphaned = store.get_todo("todo-ws-1").await.unwrap();
    assert_eq!(orphaned.workspace_id, None, "ON DELETE SET NULL must preserve todo_items row");

    // 6. CHECK constraint rejects invalid status/priority values.
    let bad_status = sqlx::query("UPDATE todo_items SET status = 'invalid_status' WHERE id = 'todo-ws-1'")
        .execute(store.pool())
        .await;
    assert!(bad_status.is_err());
    let bad_prio = sqlx::query("UPDATE todo_items SET priority = 'p9' WHERE id = 'todo-ws-1'")
        .execute(store.pool())
        .await;
    assert!(bad_prio.is_err());
}

#[tokio::test]
async fn priority_tiers_ordering_in_list_ready_and_claim_next_ready_task() {
    use lokiro_core::PriorityLevel;

    let store = seed_ws("ws-prio", "/tmp/ws-prio", &[]).await;
    for aid in ["ag-p0", "ag-p1", "ag-p2", "ag-p3"] {
        reg_agent(&store, aid, "ws-prio").await;
    }

    let base = Utc::now() - chrono::Duration::minutes(10);
    // Deliberately create lower-priority tasks EARLIER than higher-priority tasks.
    let tiers = [
        ("t-p3", PriorityLevel::P3, 0),
        ("t-p2", PriorityLevel::P2, 1),
        ("t-p1", PriorityLevel::P1, 2),
        ("t-p0", PriorityLevel::P0, 3),
    ];
    for (tid, level, offset_min) in tiers {
        let mut t = make_task(tid, "ws-prio", TaskStatus::Ready, IsolationMode::GitWorktree, &[&format!("src/{tid}.rs")]);
        t.apply_priority_level(level);
        t.created_at = base + chrono::Duration::minutes(offset_min);
        t.updated_at = t.created_at;
        store.create_task(t).await.unwrap();
    }

    // Verify migration 0013 priority index is used without TEMP B-TREE for ready queue lookup.
    let plan_rows = sqlx::query(
        "EXPLAIN QUERY PLAN SELECT * FROM tasks WHERE workspace_id = 'ws-prio' AND status = 'ready' ORDER BY priority DESC, created_at ASC",
    )
    .fetch_all(store.pool())
    .await
    .unwrap();
    let plan_text = plan_rows.iter().map(|r| r.get::<String, _>("detail")).collect::<Vec<_>>().join(" | ");
    assert!(plan_text.contains("idx_tasks_ws_priority"), "expected idx_tasks_ws_priority: {plan_text}");
    assert!(!plan_text.contains("TEMP B-TREE"), "unexpected TEMP B-TREE: {plan_text}");

    // list_ready_tasks returns strictly P0 > P1 > P2 > P3.
    let ready = store.list_ready_tasks("ws-prio", None, None, None).await.unwrap();
    let ready_ids: Vec<&str> = ready.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ready_ids, vec!["t-p0", "t-p1", "t-p2", "t-p3"]);

    // claim_next_ready_task claims P0, then P1, then P2, then P3.
    let c0 = store.claim_next_ready_task("ws-prio", None, "ag-p0", None, Some(120)).await.unwrap().unwrap();
    let c1 = store.claim_next_ready_task("ws-prio", None, "ag-p1", None, Some(120)).await.unwrap().unwrap();
    let c2 = store.claim_next_ready_task("ws-prio", None, "ag-p2", None, Some(120)).await.unwrap().unwrap();
    let c3 = store.claim_next_ready_task("ws-prio", None, "ag-p3", None, Some(120)).await.unwrap().unwrap();
    assert_eq!(c0.task.id, "t-p0");
    assert_eq!(c0.task.priority_level(), PriorityLevel::P0);
    assert_eq!(c1.task.id, "t-p1");
    assert_eq!(c1.task.priority_level(), PriorityLevel::P1);
    assert_eq!(c2.task.id, "t-p2");
    assert_eq!(c2.task.priority_level(), PriorityLevel::P2);
    assert_eq!(c3.task.id, "t-p3");
    assert_eq!(c3.task.priority_level(), PriorityLevel::P3);
    assert!(store.claim_next_ready_task("ws-prio", None, "ag-p0", None, Some(120)).await.unwrap().is_none());

    // Patching numeric priority synchronizes metadata["priority_level"] if present.
    let patched = store
        .update_task("t-p3", TaskUpdatePatch { priority: Some(PriorityLevel::P0.weight()), ..Default::default() })
        .await
        .unwrap();
    assert_eq!(patched.priority, 100);
    assert_eq!(patched.metadata["priority_level"], json!("P0"));
}

#[tokio::test]
async fn task_schedules_crud_metadata_sync_cascade_delete_and_atomic_claiming() {
    use lokiro_core::{
        PriorityLevel, ScheduleDispatchMode, ScheduleKind, ScheduleRunStatus, TaskScheduleRecord,
        TaskScheduleSpec,
    };

    let store = seed_ws("ws-sched", "/tmp/ws-sched", &[]).await;
    let t0 = chrono::DateTime::parse_from_rfc3339("2026-06-01T10:00:00Z").unwrap().with_timezone(&Utc);

    // Seed tasks with distinct priorities + a parent/child pair for cascade delete verification.
    let mut t_low = make_task("ts-low", "ws-sched", TaskStatus::Ready, IsolationMode::SharedLock, &[]);
    t_low.apply_priority_level(PriorityLevel::P3); // 10
    store.create_task(t_low).await.unwrap();

    let mut t_mid = make_task("ts-mid", "ws-sched", TaskStatus::Ready, IsolationMode::SharedLock, &[]);
    t_mid.apply_priority_level(PriorityLevel::P2); // 40
    store.create_task(t_mid).await.unwrap();

    let mut t_high = make_task("ts-high", "ws-sched", TaskStatus::Ready, IsolationMode::SharedLock, &[]);
    t_high.apply_priority_level(PriorityLevel::P1); // 70
    store.create_task(t_high).await.unwrap();

    let mut t_parent = make_task("ts-parent", "ws-sched", TaskStatus::Backlog, IsolationMode::SharedLock, &[]);
    t_parent.apply_priority_level(PriorityLevel::P2);
    store.create_task(t_parent).await.unwrap();
    let child_res = store
        .create_subtask(CreateSubtaskInput {
            workspace_id: "ws-sched".to_string(),
            parent_task_id: "ts-parent".to_string(),
            title: "Scheduled Child".to_string(),
            description: "Will cascade delete".to_string(),
            created_by_type: TaskAuthorType::Human,
            created_by_id: "human_director".to_string(),
            priority: None,
            isolation_mode: None,
            approval_policy: None,
            write_scope: vec![],
            read_scope: vec![],
            preferred_provider: None,
            edge_kind: None,
            metadata: None,
        })
        .await
        .unwrap();

    // 1. Upsert Cron schedule on ts-low WITH priority_override = 100 (P0) -> must outrank ts-high (70)!
    let s_low = store
        .upsert_task_schedule_at(
            "ts-low",
            TaskScheduleSpec {
                enabled: true,
                kind: ScheduleKind::Cron,
                cron_expr: Some("*/5 * * * *".to_string()),
                interval_seconds: None,
                run_at: None,
                timezone: "UTC".to_string(),
                priority_override: Some(100),
                run_mode: RunMode::Turbo,
                dispatch_mode: ScheduleDispatchMode::Live,
                max_runs: Some(2),
                metadata: json!({ "label": "urgent-cron" }),
            },
            "human_director",
            t0,
        )
        .await
        .unwrap();
    assert_eq!(s_low.next_run_at, Some(t0 + chrono::Duration::minutes(5)));
    assert_eq!(s_low.last_status, ScheduleRunStatus::Idle);
    assert_eq!(s_low.run_count, 0);

    // Task metadata["schedule"] must be synchronized on upsert.
    let t_low_reloaded = store.get_task("ts-low").await.unwrap();
    assert_eq!(TaskScheduleRecord::from_task_metadata(&t_low_reloaded.metadata), Some(s_low.clone()));

    // 2. Upsert Interval schedule (60s) on ts-high (priority 70) and Once schedule (at t0+60s) on ts-mid (priority 40).
    let s_high = store
        .upsert_task_schedule_at(
            "ts-high",
            TaskScheduleSpec {
                enabled: true,
                kind: ScheduleKind::Interval,
                cron_expr: None,
                interval_seconds: Some(60),
                run_at: None,
                timezone: "UTC".to_string(),
                priority_override: None,
                run_mode: RunMode::Default,
                dispatch_mode: ScheduleDispatchMode::Mock,
                max_runs: None,
                metadata: json!({}),
            },
            "human_director",
            t0,
        )
        .await
        .unwrap();
    assert_eq!(s_high.next_run_at, Some(t0 + chrono::Duration::seconds(60)));

    let s_mid = store
        .upsert_task_schedule_at(
            "ts-mid",
            TaskScheduleSpec {
                enabled: true,
                kind: ScheduleKind::Once,
                cron_expr: None,
                interval_seconds: None,
                run_at: Some(t0 + chrono::Duration::seconds(60)),
                timezone: "UTC".to_string(),
                priority_override: None,
                run_mode: RunMode::Default,
                dispatch_mode: ScheduleDispatchMode::Live,
                max_runs: None,
                metadata: json!({}),
            },
            "human_director",
            t0,
        )
        .await
        .unwrap();

    // Also schedule the child task to verify cascade deletion.
    let s_child = store
        .upsert_task_schedule_at(
            &child_res.task.id,
            TaskScheduleSpec {
                enabled: true,
                kind: ScheduleKind::Interval,
                cron_expr: None,
                interval_seconds: Some(120),
                run_at: None,
                timezone: "UTC".to_string(),
                priority_override: None,
                run_mode: RunMode::Default,
                dispatch_mode: ScheduleDispatchMode::Live,
                max_runs: None,
                metadata: json!({}),
            },
            "human_director",
            t0,
        )
        .await
        .unwrap();

    // 3. list_workspace_schedules orders by COALESCE(priority_override, t.priority) DESC:
    // ts-low (override 100) > ts-high (70) > ts-mid (40, next +60s) > child (40, next +120s).
    let ws_scheds = store.list_workspace_schedules("ws-sched").await.unwrap();
    let ws_task_ids: Vec<&str> = ws_scheds.iter().map(|s| s.task_id.as_str()).collect();
    assert_eq!(ws_task_ids, vec!["ts-low", "ts-high", "ts-mid", child_res.task.id.as_str()]);

    // 4. Verify idx_task_schedules_due index is used for due schedule lookup.
    let due_plan = sqlx::query(
        "EXPLAIN QUERY PLAN SELECT s.* FROM task_schedules s INNER JOIN tasks t ON t.id = s.task_id WHERE s.enabled = 1 AND s.next_run_at IS NOT NULL AND s.next_run_at <= '2026-06-01T10:10:00.000000000Z' ORDER BY COALESCE(s.priority_override, t.priority) DESC, s.next_run_at ASC LIMIT 10",
    )
    .fetch_all(store.pool())
    .await
    .unwrap();
    let due_plan_text = due_plan.iter().map(|r| r.get::<String, _>("detail")).collect::<Vec<_>>().join(" | ");
    assert!(due_plan_text.contains("idx_task_schedules_due"), "expected idx_task_schedules_due: {due_plan_text}");

    // 5. At t0 + 5m, all 4 schedules are due; list_due_schedules_prioritized respects priority_override + limit.
    let t_due = t0 + chrono::Duration::minutes(5);
    let due_top3 = store.list_due_schedules_prioritized(t_due, 3).await.unwrap();
    let due_ids: Vec<&str> = due_top3.iter().map(|s| s.task_id.as_str()).collect();
    assert_eq!(due_ids, vec!["ts-low", "ts-high", "ts-mid"]);

    // 6. Atomic due-schedule claiming prevents double-firing and advances next_run_at.
    let expected_low_next = s_low.next_run_at.unwrap();
    let claimed_low = store
        .claim_due_schedule_atomic(&s_low.id, expected_low_next, t_due)
        .await
        .unwrap()
        .expect("first claim must succeed");
    assert_eq!(claimed_low.run_count, 1);
    assert!(claimed_low.enabled);
    assert_eq!(claimed_low.last_status, ScheduleRunStatus::Triggered);
    assert_eq!(claimed_low.next_run_at, Some(t_due + chrono::Duration::minutes(5)));

    // Immediate second claim with the stale expected_next_run_at must return None!
    let duplicate_claim = store
        .claim_due_schedule_atomic(&s_low.id, expected_low_next, t_due)
        .await
        .unwrap();
    assert!(duplicate_claim.is_none(), "double claim must be rejected atomically");

    // Claiming 2nd time at t_due + 5m hits max_runs=2 -> auto-disables and clears next_run_at.
    let t_due2 = t_due + chrono::Duration::minutes(5);
    let claimed_low2 = store
        .claim_due_schedule_atomic(&s_low.id, claimed_low.next_run_at.unwrap(), t_due2)
        .await
        .unwrap()
        .expect("second claim up to max_runs=2 must succeed");
    assert_eq!(claimed_low2.run_count, 2);
    assert!(!claimed_low2.enabled);
    assert_eq!(claimed_low2.next_run_at, None);

    // One-shot schedule auto-disables after its single claim.
    let claimed_once = store
        .claim_due_schedule_atomic(&s_mid.id, s_mid.next_run_at.unwrap(), t_due)
        .await
        .unwrap()
        .expect("once schedule claim must succeed");
    assert_eq!(claimed_once.run_count, 1);
    assert!(!claimed_once.enabled);
    assert_eq!(claimed_once.next_run_at, None);

    // 7. record_schedule_trigger_result emits task.schedule_triggered / skipped / failed and syncs metadata.
    let trig = store
        .record_schedule_trigger_result(&s_low.id, ScheduleRunStatus::Triggered, Some("run-sched-1"), None, t_due)
        .await
        .unwrap();
    assert_eq!(trig.last_run_id.as_deref(), Some("run-sched-1"));
    let skipped = store
        .record_schedule_trigger_result(&s_high.id, ScheduleRunStatus::SkippedBusy, None, Some("task busy"), t_due)
        .await
        .unwrap();
    assert_eq!(skipped.last_status, ScheduleRunStatus::SkippedBusy);
    assert_eq!(skipped.last_error.as_deref(), Some("task busy"));
    let failed = store
        .record_schedule_trigger_result(&s_mid.id, ScheduleRunStatus::Failed, None, Some("compile failed"), t_due)
        .await
        .unwrap();
    assert_eq!(failed.last_status, ScheduleRunStatus::Failed);
    assert_eq!(
        TaskScheduleRecord::from_task_metadata(&store.get_task("ts-mid").await.unwrap().metadata)
            .unwrap()
            .last_error
            .as_deref(),
        Some("compile failed")
    );

    let events = store.list_timeline("ws-sched", None, None, None, Some(100)).await.unwrap();
    let event_types: Vec<&str> = events.iter().map(|e| e.event_type.as_str()).collect();
    assert!(event_types.contains(&"task.schedule_updated"));
    assert!(event_types.contains(&"task.schedule_triggered"));
    assert!(event_types.contains(&"task.schedule_skipped"));
    assert!(event_types.contains(&"task.schedule_failed"));

    // 8. delete_task_schedule removes DB row and cleans tasks.metadata_json["schedule"].
    assert!(store.delete_task_schedule("ts-high", "human_director").await.unwrap());
    assert!(store.get_task_schedule("ts-high").await.unwrap().is_none());
    assert!(store.get_task("ts-high").await.unwrap().metadata.get("schedule").is_none());
    assert!(!store.delete_task_schedule("ts-high", "human_director").await.unwrap());

    // 9. Cascade delete of parent task removes child's task_schedules row automatically via FK ON DELETE CASCADE.
    assert!(store.get_task_schedule_by_id(&s_child.id).await.unwrap().is_some());
    store.delete_task("ts-parent").await.unwrap();
    assert!(store.get_task_schedule_by_id(&s_child.id).await.unwrap().is_none());

    // 10. Concurrent file-backed WAL double-claim race: strictly 1 winner!
    let tmp_dir = std::env::temp_dir().join(format!("lokiro-sched-race-{}", uuid::Uuid::new_v4()));
    let db_path = tmp_dir.join("race.db");
    let wal_store = Store::connect_path(&db_path).await.unwrap();
    wal_store.create_workspace(make_workspace("ws-race", "/tmp/ws-race")).await.unwrap();
    wal_store
        .create_task(make_task("t-race", "ws-race", TaskStatus::Ready, IsolationMode::SharedLock, &[]))
        .await
        .unwrap();
    let race_sched = wal_store
        .upsert_task_schedule_at(
            "t-race",
            TaskScheduleSpec {
                enabled: true,
                kind: ScheduleKind::Interval,
                cron_expr: None,
                interval_seconds: Some(60),
                run_at: None,
                timezone: "UTC".to_string(),
                priority_override: None,
                run_mode: RunMode::Default,
                dispatch_mode: ScheduleDispatchMode::Live,
                max_runs: None,
                metadata: json!({}),
            },
            "human_director",
            t0,
        )
        .await
        .unwrap();
    let expected = race_sched.next_run_at.unwrap();
    let fire_at = t0 + chrono::Duration::seconds(90);
    let (r1, r2, r3, r4) = tokio::join!(
        wal_store.claim_due_schedule_atomic(&race_sched.id, expected, fire_at),
        wal_store.claim_due_schedule_atomic(&race_sched.id, expected, fire_at),
        wal_store.claim_due_schedule_atomic(&race_sched.id, expected, fire_at),
        wal_store.claim_due_schedule_atomic(&race_sched.id, expected, fire_at),
    );
    let winners = [r1, r2, r3, r4].into_iter().filter(|r| r.as_ref().ok().and_then(|o| o.as_ref()).is_some()).count();
    assert_eq!(winners, 1, "BEGIN IMMEDIATE atomic schedule claim must allow strictly 1 winner");
    wal_store.pool().close().await;
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn sequential_single_window_migration_execution_mode_and_dialogue_persistence() {
    use lokiro_store::{SharedSessionRecord, StartRunOptions};

    let store = Store::in_memory().await.unwrap();

    // 1. Verify migration version 15 is applied.
    let max_ver: i64 = sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(max_ver, 15, "migration 0015_sequential_single_window must be version 15");

    // 2. Workspace defaults to sequential_single_window, persists parallel override, and updates via patch.
    let mut ws = make_workspace("ws-em", "/tmp/ws-em");
    assert_eq!(ws.default_execution_mode, ExecutionMode::SequentialSingleWindow);
    ws.default_execution_mode = ExecutionMode::Parallel;
    let created = store.create_workspace(ws).await.unwrap();
    assert_eq!(created.default_execution_mode, ExecutionMode::Parallel);
    assert_eq!(store.get_workspace("ws-em").await.unwrap().default_execution_mode, ExecutionMode::Parallel);

    let patched = store
        .update_workspace(
            "ws-em",
            WorkspaceUpdatePatch {
                default_execution_mode: Some(ExecutionMode::SequentialSingleWindow),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(patched.default_execution_mode, ExecutionMode::SequentialSingleWindow);
    assert_eq!(
        store.get_workspace("ws-em").await.unwrap().default_execution_mode,
        ExecutionMode::SequentialSingleWindow
    );

    // 3. resolve_or_create_workspace_by_path_with_modes persists both default_run_mode and default_execution_mode.
    let (resolved_ws, was_created) = store
        .resolve_or_create_workspace_by_path_with_modes(
            "/tmp/ws-em-resolved",
            Some("EM Resolved"),
            None,
            None,
            Some(RunMode::Turbo),
            Some(ExecutionMode::Parallel),
        )
        .await
        .unwrap();
    assert!(was_created);
    assert_eq!(resolved_ws.default_run_mode, RunMode::Turbo);
    assert_eq!(resolved_ws.default_execution_mode, ExecutionMode::Parallel);
    assert_eq!(
        store.get_workspace(&resolved_ws.id).await.unwrap().default_execution_mode,
        ExecutionMode::Parallel
    );

    // 4. start_run defaults to SequentialSingleWindow; start_run_with_options persists explicit mode and audits it.
    let t1 = make_task("t-em-1", "ws-em", TaskStatus::Ready, IsolationMode::SharedLock, &["src/a.rs"]);
    let t2 = make_task("t-em-2", "ws-em", TaskStatus::Ready, IsolationMode::SharedLock, &["src/b.rs"]);
    store.create_task(t1).await.unwrap();
    store.create_task(t2).await.unwrap();
    let tasks = store.list_tasks("ws-em", None).await.unwrap();
    let plan = compile_workflow(&tasks, &[], &["t-em-1".to_string()], &compile_opts(&["t-em-1"])).unwrap();

    let (default_run, _, _) = store.start_run("ws-em", plan.clone(), "human_director").await.unwrap();
    assert_eq!(default_run.execution_mode, ExecutionMode::SequentialSingleWindow);
    store.update_run_status(&default_run.id, RunStatus::Cancelled, "human_director").await.unwrap();

    let started = store
        .start_run_with_options(
            "ws-em",
            plan,
            "human_director",
            StartRunOptions {
                resume_from_checkpoint: false,
                supersede_active_runs: true,
                run_mode: RunMode::Default,
                execution_mode: ExecutionMode::Parallel,
            },
        )
        .await
        .unwrap();
    assert_eq!(started.run.execution_mode, ExecutionMode::Parallel);
    assert_eq!(store.get_run(&started.run.id).await.unwrap().execution_mode, ExecutionMode::Parallel);

    let run_events = store.list_timeline("ws-em", Some(&started.run.id), None, None, Some(50)).await.unwrap();
    let started_ev = run_events.iter().find(|e| e.event_type == "run.started").expect("run.started event");
    assert_eq!(started_ev.payload["execution_mode"], "parallel");

    // 5. update_run_execution_mode persists change, emits run.execution_mode_changed, and is idempotent on repeat.
    let switched = store
        .update_run_execution_mode(&started.run.id, ExecutionMode::SequentialSingleWindow, "director_1")
        .await
        .unwrap();
    assert_eq!(switched.execution_mode, ExecutionMode::SequentialSingleWindow);
    assert_eq!(
        store.get_run(&started.run.id).await.unwrap().execution_mode,
        ExecutionMode::SequentialSingleWindow
    );

    // Repeating same mode must not emit a duplicate audit event.
    let noop = store
        .update_run_execution_mode(&started.run.id, ExecutionMode::SequentialSingleWindow, "director_1")
        .await
        .unwrap();
    assert_eq!(noop.execution_mode, ExecutionMode::SequentialSingleWindow);

    let mode_events = store
        .list_timeline("ws-em", Some(&started.run.id), None, Some("run.execution_mode_changed"), Some(10))
        .await
        .unwrap();
    assert_eq!(mode_events.len(), 1);
    assert_eq!(mode_events[0].actor, "director_1");
    assert_eq!(mode_events[0].payload["execution_mode"], "sequential_single_window");
    assert_eq!(mode_events[0].payload["previous_execution_mode"], "parallel");

    // 6. Terminal runs reject update_run_execution_mode with Conflict.
    store.update_run_status(&started.run.id, RunStatus::Completed, "human_director").await.unwrap();
    let conflict_err = store
        .update_run_execution_mode(&started.run.id, ExecutionMode::Parallel, "human_director")
        .await
        .unwrap_err();
    assert!(matches!(conflict_err, LokiroError::Conflict(_)));

    // 7. SQLite CHECK constraints reject invalid execution_mode strings on both tables.
    let bad_ws = sqlx::query("UPDATE workspaces SET default_execution_mode = 'invalid_mode' WHERE id = 'ws-em'")
        .execute(store.pool())
        .await;
    assert!(bad_ws.is_err(), "CHECK constraint must reject invalid workspaces.default_execution_mode");

    let bad_run = sqlx::query("UPDATE workflow_runs SET execution_mode = 'invalid_mode' WHERE id = ?")
        .bind(&started.run.id)
        .execute(store.pool())
        .await;
    assert!(bad_run.is_err(), "CHECK constraint must reject invalid workflow_runs.execution_mode");

    // 8. Dialogue incremental notes, adjustment records, and targeted shared_session deletion roundtrip cleanly.
    let now = Utc::now();
    let note = IncrementalDialogueNote {
        id: "note-store-1".to_string(),
        run_id: Some(started.run.id.clone()),
        source_task_id: Some("t-em-1".to_string()),
        target_task_id: Some("t-em-2".to_string()),
        conversation_id: Some("conv-single-1".to_string()),
        action: DialogueTriageAction::AppendIncrementalContext,
        content: "Reuse the shared SQLite connection pool helper".to_string(),
        rationale: Some("Avoid duplicate pool setup".to_string()),
        author: "orchestrator".to_string(),
        applied: false,
        created_at: now,
        applied_at: None,
    };
    let updated_t2 = store
        .append_task_incremental_dialogue_note("t-em-2", &note, "orchestrator")
        .await
        .unwrap();
    assert_eq!(updated_t2.version, 2);
    let saved_notes: Vec<IncrementalDialogueNote> = serde_json::from_value(
        updated_t2.metadata["incremental_dialogue_notes"].clone(),
    )
    .unwrap();
    assert_eq!(saved_notes, vec![note]);

    let adj = DialogueAdjustmentRecord {
        id: "adj-store-1".to_string(),
        workspace_id: "ws-em".to_string(),
        run_id: Some(started.run.id.clone()),
        source_task_id: "t-em-1".to_string(),
        target_task_id: Some("t-em-2".to_string()),
        conversation_id: Some("conv-single-1".to_string()),
        round: 1,
        action: DialogueTriageAction::AdjustNextTaskContent,
        decision: DialogueTriageDecision {
            action: DialogueTriageAction::AdjustNextTaskContent,
            has_supplemental_details: true,
            rationale: "Propagate migration constraint".to_string(),
            next_task_id: Some("t-em-2".to_string()),
            adjusted_next_description: Some("Updated task 2 description".to_string()),
            clarification_round: 1,
            ..Default::default()
        },
        previous_content: Some("Desc t-em-2".to_string()),
        adjusted_content: Some("Updated task 2 description".to_string()),
        applied: true,
        actor: "orchestrator".to_string(),
        created_at: now,
    };
    store.record_dialogue_adjustment(&adj).await.unwrap();
    let listed_adj = store
        .list_dialogue_adjustments("ws-em", Some(&started.run.id), Some(10))
        .await
        .unwrap();
    assert_eq!(listed_adj, vec![adj]);

    let sess = SharedSessionRecord {
        scope_key: format!("run:{}", started.run.id),
        parent_task_id: "__single_window__".to_string(),
        conversation_id: "conv-single-1".to_string(),
        provider: AgentProvider::Codex,
        transport: AgentTransport::CodexAppServer,
        model: Some("gpt-6.3-astra".to_string()),
        turns_json: json!({ "turns": [] }),
        updated_at: now,
    };
    store.upsert_shared_session(sess.clone()).await.unwrap();
    assert!(store.has_shared_session(&sess.scope_key, &sess.parent_task_id).await.unwrap());
    assert!(store.delete_shared_session(&sess.scope_key, &sess.parent_task_id).await.unwrap());
    assert!(!store.has_shared_session(&sess.scope_key, &sess.parent_task_id).await.unwrap());
    assert!(!store.delete_shared_session(&sess.scope_key, &sess.parent_task_id).await.unwrap());
}
