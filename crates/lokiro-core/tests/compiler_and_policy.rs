use chrono::{TimeZone, Utc};
use serde_json::json;

use lokiro_core::{
    AncestorContextSlice, ApprovalPolicy, CompileOptions, DiscoveryMode, DiscoveryPolicy,
    DiscussionChannel, EdgeKind, ExecutionOrder, IsolationMode, LokiroError, MasterContextDoc,
    SenderType, SiblingTaskSlice, TaskAuthorType, TaskEdge, TaskNode, TaskStatus,
    UpstreamHandoffSlice, allowed_peers, build_context_packet, can_direct_message, can_discover,
    can_post_message, compile_workflow, compile_workflow_with_docs, remaining_budget,
    score_doc_relevance, scopes_overlap,
};

fn ts(sec: i64) -> chrono::DateTime<Utc> {
    Utc.timestamp_opt(1_700_000_000 + sec, 0).unwrap()
}

fn make_task(id: &str, status: TaskStatus, isolation: IsolationMode, scope: &[&str]) -> TaskNode {
    TaskNode {
        id: id.to_string(),
        workspace_id: "ws-1".to_string(),
        title: format!("Task {id}"),
        description: format!("Description for {id}"),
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
        kanban_column: "backlog".to_string(),
        position_x: 0.0,
        position_y: 0.0,
        version: 1,
        metadata: json!({}),
        created_at: ts(1),
        updated_at: ts(1),
    }
}

fn make_edge(from: &str, to: &str, kind: EdgeKind) -> TaskEdge {
    TaskEdge {
        id: format!("edge-{from}-{to}-{kind}"),
        workspace_id: "ws-1".to_string(),
        from_task_id: from.to_string(),
        to_task_id: to.to_string(),
        kind,
        condition: None,
        created_at: ts(1),
    }
}

#[test]
fn diamond_dag_compiles_deterministically() {
    let tasks = vec![
        make_task("d", TaskStatus::Backlog, IsolationMode::SharedLock, &["crates/d/**"]),
        make_task("b", TaskStatus::Backlog, IsolationMode::SharedLock, &["crates/b/**"]),
        make_task("c", TaskStatus::Backlog, IsolationMode::SharedLock, &["crates/c/**"]),
        make_task("a", TaskStatus::Ready, IsolationMode::SharedLock, &["crates/a/**"]),
    ];
    let edges = vec![
        make_edge("b", "d", EdgeKind::HardDependency),
        make_edge("a", "b", EdgeKind::HardDependency),
        make_edge("c", "d", EdgeKind::ArtifactHandoff),
        make_edge("a", "c", EdgeKind::HardDependency),
    ];

    let opts = CompileOptions {
        entry_task_ids: vec!["a".to_string()],
        max_parallel_per_wave: None,
        include_pinned_context: true,
    };

    let plan1 = compile_workflow(&tasks, &edges, &["a".to_string()], &opts).unwrap();
    assert!(!plan1.has_errors);
    assert_eq!(plan1.execution_order, ExecutionOrder::BottomUp);
    assert_eq!(plan1.included_task_ids, vec!["a", "b", "c", "d"]);
    assert_eq!(plan1.leaf_task_ids, vec!["d"]);
    assert_eq!(plan1.human_confirm_task_ids, vec!["d"]);
    // Unified Bottom-Up waves: Wave 0 = d (leaf), Wave 1 = [b, c], Wave 2 = a (root)
    assert_eq!(plan1.waves.len(), 3);
    assert_eq!(plan1.waves[0].lanes.len(), 1);
    assert_eq!(plan1.waves[0].lanes[0].task_id, "d");
    assert!(plan1.waves[0].lanes[0].requires_human_confirmation);
    assert_eq!(plan1.waves[1].lanes.len(), 2);
    assert!(!plan1.waves[1].is_serial_barrier);
    assert_eq!(plan1.waves[2].lanes.len(), 1);
    assert_eq!(plan1.waves[2].lanes[0].task_id, "a");

    // Reversed input order yields the exact same deterministic plan_hash
    let mut rev_tasks = tasks;
    rev_tasks.reverse();
    let mut rev_edges = edges;
    rev_edges.reverse();
    let plan2 = compile_workflow(&rev_tasks, &rev_edges, &["a".to_string()], &opts).unwrap();
    assert_eq!(plan1.plan_hash, plan2.plan_hash);
    assert!(plan1.plan_hash.starts_with("sha256:"));
}

#[test]
fn cycle_detection_returns_exact_cycle_path() {
    let tasks = vec![
        make_task("a", TaskStatus::Ready, IsolationMode::ReadOnly, &[]),
        make_task("b", TaskStatus::Backlog, IsolationMode::ReadOnly, &[]),
        make_task("c", TaskStatus::Backlog, IsolationMode::ReadOnly, &[]),
        make_task("d", TaskStatus::Backlog, IsolationMode::ReadOnly, &[]),
    ];
    let edges = vec![
        make_edge("a", "b", EdgeKind::HardDependency),
        make_edge("b", "c", EdgeKind::HardDependency),
        make_edge("c", "b", EdgeKind::HardDependency),
        make_edge("c", "d", EdgeKind::HardDependency),
    ];
    let opts = CompileOptions {
        entry_task_ids: vec!["a".to_string()],
        max_parallel_per_wave: None,
        include_pinned_context: true,
    };

    let err = compile_workflow(&tasks, &edges, &["a".to_string()], &opts).unwrap_err();
    match err {
        LokiroError::CycleDetected(path) => {
            assert_eq!(path, vec!["b", "c", "b"]);
        }
        other => panic!("expected CycleDetected, got {other:?}"),
    }
}

#[test]
fn subtree_slicing_skips_cancelled_and_confirms_all_leaves() {
    let tasks = vec![
        make_task("a", TaskStatus::Backlog, IsolationMode::SharedLock, &["a/**"]),
        make_task("b", TaskStatus::Backlog, IsolationMode::SharedLock, &["b/**"]),
        make_task("c", TaskStatus::Ready, IsolationMode::SharedLock, &["c/**"]),
        make_task("d", TaskStatus::Backlog, IsolationMode::SharedLock, &["d/**"]),
        make_task("e", TaskStatus::Cancelled, IsolationMode::SharedLock, &["e/**"]),
    ];
    let edges = vec![
        make_edge("a", "b", EdgeKind::HardDependency),
        make_edge("b", "c", EdgeKind::HardDependency),
        make_edge("c", "d", EdgeKind::HardDependency),
        make_edge("c", "e", EdgeKind::HardDependency),
    ];

    let opts = CompileOptions {
        entry_task_ids: vec!["c".to_string()],
        max_parallel_per_wave: None,
        include_pinned_context: true,
    };
    let plan = compile_workflow(&tasks, &edges, &["c".to_string()], &opts).unwrap();
    assert!(!plan.has_errors);
    assert_eq!(plan.included_task_ids, vec!["c", "d"]);
    assert_eq!(plan.leaf_task_ids, vec!["d"]);
    assert_eq!(plan.human_confirm_task_ids, vec!["d"]);
    assert_eq!(plan.waves.len(), 2);
    assert_eq!(plan.waves[0].lanes[0].task_id, "d");
    assert_eq!(plan.waves[1].lanes[0].task_id, "c");
    assert!(
        plan.diagnostics
            .iter()
            .any(|d| d.code == "CANCELLED_DOWNSTREAM_SKIPPED")
    );
    assert!(
        plan.diagnostics
            .iter()
            .any(|d| d.code == "LEAF_HUMAN_CONFIRMATION_ENABLED")
    );
}

#[test]
fn write_scope_overlap_auto_serializes_shared_lock_and_parallelizes_worktrees() {
    // Verify scopes_overlap predicate directly
    assert!(scopes_overlap(
        &["crates/lokiro-core/**".to_string()],
        &["crates/lokiro-core/src/compiler.rs".to_string()]
    ));
    assert!(scopes_overlap(
        &["src/**".to_string()],
        &["src/api/*".to_string()]
    ));
    assert!(!scopes_overlap(
        &["crates/lokiro-core/**".to_string()],
        &["crates/lokiro-store/**".to_string()]
    ));
    assert!(!scopes_overlap(
        &["crates/lokiro-core/src/a.rs".to_string()],
        &["crates/lokiro-core/src/b.rs".to_string()]
    ));
    assert!(!scopes_overlap(
        &["crates/core/**".to_string()],
        &["crates/core-extra/**".to_string()]
    ));

    // SharedLock overlap splits into parallel wave + serial barrier
    let mut root = make_task("root", TaskStatus::Ready, IsolationMode::ReadOnly, &[]);
    root.priority = 100;
    let mut t1 = make_task("t1", TaskStatus::Backlog, IsolationMode::SharedLock, &["crates/core/**"]);
    t1.priority = 50;
    let mut t2 = make_task(
        "t2",
        TaskStatus::Backlog,
        IsolationMode::SharedLock,
        &["crates/core/src/model.rs"],
    );
    t2.priority = 40;
    let mut t3 = make_task("t3", TaskStatus::Backlog, IsolationMode::SharedLock, &["web/**"]);
    t3.priority = 30;

    let edges = vec![
        make_edge("root", "t1", EdgeKind::HardDependency),
        make_edge("root", "t2", EdgeKind::HardDependency),
        make_edge("root", "t3", EdgeKind::HardDependency),
    ];

    let opts = CompileOptions {
        entry_task_ids: vec!["root".to_string()],
        max_parallel_per_wave: None,
        include_pinned_context: true,
    };

    let plan = compile_workflow(&[root.clone(), t1, t2, t3], &edges, &["root".to_string()], &opts)
        .unwrap();
    assert_eq!(plan.waves.len(), 3);
    // Wave 0: t1 (crates/core/**) and t3 (web/**) leaves run in parallel
    assert!(!plan.waves[0].is_serial_barrier);
    let w0_ids: Vec<&str> = plan.waves[0].lanes.iter().map(|l| l.task_id.as_str()).collect();
    assert_eq!(w0_ids, vec!["t1", "t3"]);
    // Wave 1: t2 leaf behind serial barrier
    assert!(plan.waves[1].is_serial_barrier);
    assert_eq!(plan.waves[1].lanes[0].task_id, "t2");
    // Wave 2: root rolls up confirmed leaves
    assert_eq!(plan.waves[2].lanes[0].task_id, "root");
    assert!(
        plan.diagnostics
            .iter()
            .any(|d| d.code == "SERIAL_BARRIER_INSERTED")
    );

    // GitWorktree tasks with overlapping write_scope remain in the SAME Wave 0 with warning
    let w1 = make_task("w1", TaskStatus::Backlog, IsolationMode::GitWorktree, &["crates/core/**"]);
    let w2 = make_task(
        "w2",
        TaskStatus::Backlog,
        IsolationMode::GitWorktree,
        &["crates/core/src/compiler.rs"],
    );
    let wt_edges = vec![
        make_edge("root", "w1", EdgeKind::HardDependency),
        make_edge("root", "w2", EdgeKind::HardDependency),
    ];
    let wt_plan = compile_workflow(&[root, w1, w2], &wt_edges, &["root".to_string()], &opts).unwrap();
    assert_eq!(wt_plan.waves.len(), 2);
    assert_eq!(wt_plan.waves[0].lanes.len(), 2);
    assert!(!wt_plan.waves[0].is_serial_barrier);
    assert_eq!(wt_plan.waves[1].lanes[0].task_id, "root");
    assert!(
        wt_plan
            .diagnostics
            .iter()
            .any(|d| d.code == "WORKTREE_MERGE_OVERLAP")
    );
}

#[test]
fn discovery_isolation_visibility_and_message_budgets() {
    let mut t_iso = make_task("iso", TaskStatus::Ready, IsolationMode::ReadOnly, &[]);
    t_iso.discovery_policy = DiscoveryPolicy {
        mode: DiscoveryMode::Isolated,
        ..Default::default()
    };

    let mut t_updown = make_task("updown", TaskStatus::Backlog, IsolationMode::ReadOnly, &[]);
    t_updown.discovery_policy = DiscoveryPolicy {
        mode: DiscoveryMode::UpDownOnly,
        max_messages_per_run: 5,
        allow_direct_peer_messaging: true,
        ..Default::default()
    };

    let mut t_wave1 = make_task("w1", TaskStatus::Backlog, IsolationMode::ReadOnly, &[]);
    t_wave1.discovery_policy = DiscoveryPolicy {
        mode: DiscoveryMode::SameWave,
        max_messages_per_run: 3,
        ..Default::default()
    };

    let mut t_wave2 = make_task("w2", TaskStatus::Backlog, IsolationMode::ReadOnly, &[]);
    t_wave2.discovery_policy = DiscoveryPolicy {
        mode: DiscoveryMode::ChannelScoped,
        allowed_channels: vec!["backend-sync".to_string()],
        allowed_peer_ids: vec!["w1".to_string()],
        max_messages_per_run: 2,
        ..Default::default()
    };

    let edges = vec![
        make_edge("iso", "updown", EdgeKind::HardDependency),
        make_edge("updown", "w1", EdgeKind::HardDependency),
        make_edge("updown", "w2", EdgeKind::HardDependency),
    ];
    let opts = CompileOptions {
        entry_task_ids: vec!["iso".to_string()],
        max_parallel_per_wave: None,
        include_pinned_context: true,
    };

    let plan = compile_workflow(
        &[t_iso.clone(), t_updown.clone(), t_wave1.clone(), t_wave2.clone()],
        &edges,
        &["iso".to_string()],
        &opts,
    )
    .unwrap();

    // Isolated sees nobody
    assert!(allowed_peers(&plan, "iso").is_empty());
    assert!(!can_discover(&plan, "iso", "updown"));

    // UpDownOnly sees immediate neighbors only
    assert!(can_discover(&plan, "updown", "iso"));
    assert!(can_discover(&plan, "updown", "w1"));
    assert!(can_discover(&plan, "updown", "w2"));
    assert!(can_direct_message(&t_updown, "w1", Some(&plan)).is_ok());

    // SameWave sees wave sibling w2 and upstream updown, NOT iso
    assert!(can_discover(&plan, "w1", "w2"));
    assert!(can_discover(&plan, "w1", "updown"));
    assert!(!can_discover(&plan, "w1", "iso"));

    // ChannelScoped sees explicit allowed_peer_ids w1, NOT iso
    assert!(can_discover(&plan, "w2", "w1"));
    assert!(!can_discover(&plan, "w2", "iso"));

    // Message budget evaluation & HumanDirector bypass
    let channel = DiscussionChannel {
        id: "ch-1".to_string(),
        workspace_id: "ws-1".to_string(),
        run_id: Some("run-1".to_string()),
        name: "backend-sync".to_string(),
        topic: "Sync".to_string(),
        participant_task_ids: vec!["w2".to_string()],
        message_budget: 2,
        created_at: ts(1),
    };
    assert_eq!(remaining_budget(2, 1), 1);
    assert_eq!(
        can_post_message(&channel, Some(&t_wave2), SenderType::Agent, 0, 0).unwrap(),
        1
    );
    assert_eq!(
        can_post_message(&channel, Some(&t_wave2), SenderType::Agent, 1, 1).unwrap(),
        0
    );
    let err = can_post_message(&channel, Some(&t_wave2), SenderType::Agent, 2, 2).unwrap_err();
    assert!(matches!(err, LokiroError::PolicyViolation(_)));

    // HumanDirector always bypasses budget
    assert!(can_post_message(&channel, None, SenderType::HumanDirector, 999, 999).is_ok());
}

#[test]
fn context_packet_slicing_respects_pinned_scoring_and_budget() {
    let mut task = make_task(
        "t1",
        TaskStatus::Ready,
        IsolationMode::SharedLock,
        &["crates/lokiro-core/**"],
    );
    task.context_doc_ids = vec!["doc-explicit".to_string()];

    let docs = vec![
        MasterContextDoc {
            id: "doc-pinned".to_string(),
            workspace_id: "ws-1".to_string(),
            slug: "invariants".to_string(),
            title: "Invariants".to_string(),
            content: "Always obey WAL.".to_string(),
            version: 1,
            pinned: true,
            tags: vec![],
            updated_by: "human".to_string(),
            created_at: ts(1),
            updated_at: ts(1),
        },
        MasterContextDoc {
            id: "doc-explicit".to_string(),
            workspace_id: "ws-1".to_string(),
            slug: "api".to_string(),
            title: "API".to_string(),
            content: "Use rmcp 3.12.".to_string(),
            version: 1,
            pinned: false,
            tags: vec![],
            updated_by: "human".to_string(),
            created_at: ts(1),
            updated_at: ts(1),
        },
        MasterContextDoc {
            id: "doc-tagged".to_string(),
            workspace_id: "ws-1".to_string(),
            slug: "core-guide".to_string(),
            title: "Core Guide".to_string(),
            content: "x".repeat(400),
            version: 1,
            pinned: false,
            tags: vec!["lokiro-core".to_string()],
            updated_by: "human".to_string(),
            created_at: ts(1),
            updated_at: ts(1),
        },
    ];

    let plan = compile_workflow_with_docs(&[task.clone()], &[], &docs, &["t1".to_string()], &CompileOptions {
        entry_task_ids: vec!["t1".to_string()],
        max_parallel_per_wave: None,
        include_pinned_context: true,
    })
    .unwrap();
    assert_eq!(plan.context_plan[0].pinned_doc_ids, vec!["doc-pinned"]);
    assert_eq!(
        plan.context_plan[0].doc_ids,
        vec!["doc-explicit", "doc-tagged"]
    );

    let packet = build_context_packet(
        &task,
        Some("run-1"),
        &docs,
        vec![UpstreamHandoffSlice {
            task_id: "t0".to_string(),
            task_title: "T0".to_string(),
            edge_kind: EdgeKind::HardDependency,
            diff_summary: None,
            handoff_summary: Some("Done".to_string()),
        }],
        vec![],
        vec![],
        Some(50),
    );
    assert_eq!(packet.pinned_docs.len(), 1);
    assert_eq!(packet.scoped_docs.len(), 1);
    assert_eq!(packet.scoped_docs[0].id, "doc-explicit");
    assert!(packet.packet_sha256.starts_with("sha256:"));
}

#[test]
fn bottom_up_compilation_runs_leaves_first_and_enforces_human_confirm_on_leaves() {
    let root = make_task("root", TaskStatus::Ready, IsolationMode::SharedLock, &["root/**"]);
    let mut mid = make_task("mid", TaskStatus::Backlog, IsolationMode::SharedLock, &["mid/**"]);
    mid.parent_task_id = Some("root".to_string());
    let mut leaf1 = make_task("leaf1", TaskStatus::Backlog, IsolationMode::GitWorktree, &["leaf1/**"]);
    leaf1.parent_task_id = Some("mid".to_string());
    leaf1.created_by_type = TaskAuthorType::Agent;
    let mut leaf2 = make_task("leaf2", TaskStatus::Backlog, IsolationMode::GitWorktree, &["leaf2/**"]);
    leaf2.parent_task_id = Some("mid".to_string());
    leaf2.created_by_type = TaskAuthorType::Agent;
    let mut leaf3 = make_task("leaf3", TaskStatus::Backlog, IsolationMode::GitWorktree, &["leaf3/**"]);
    leaf3.parent_task_id = Some("root".to_string());

    let edges = vec![
        make_edge("root", "mid", EdgeKind::HardDependency),
        make_edge("root", "leaf3", EdgeKind::HardDependency),
        make_edge("mid", "leaf1", EdgeKind::HardDependency),
        make_edge("mid", "leaf2", EdgeKind::HardDependency),
    ];

    let opts = CompileOptions {
        entry_task_ids: vec!["root".to_string()],
        max_parallel_per_wave: None,
        include_pinned_context: true,
    };

    let plan = compile_workflow(
        &[root, mid, leaf1, leaf2, leaf3],
        &edges,
        &["root".to_string()],
        &opts,
    )
    .unwrap();

    assert!(!plan.has_errors);
    assert_eq!(plan.execution_order, ExecutionOrder::BottomUp);
    assert_eq!(plan.leaf_task_ids, vec!["leaf1", "leaf2", "leaf3"]);
    assert_eq!(plan.human_confirm_task_ids, vec!["leaf1", "leaf2", "leaf3"]);

    // Wave 0 = bottom leaves (leaf1, leaf2, leaf3); Wave 1 = mid; Wave 2 = root
    assert_eq!(plan.waves.len(), 3);
    let w0: Vec<&str> = plan.waves[0].lanes.iter().map(|l| l.task_id.as_str()).collect();
    assert_eq!(w0, vec!["leaf1", "leaf2", "leaf3"]);
    assert!(plan.waves[0].lanes.iter().all(|l| l.is_leaf && l.requires_human_confirmation));
    assert_eq!(
        plan.waves[1].lanes.iter().map(|l| l.task_id.as_str()).collect::<Vec<_>>(),
        vec!["mid"]
    );
    assert!(!plan.waves[1].lanes[0].is_leaf);
    assert_eq!(
        plan.waves[2].lanes.iter().map(|l| l.task_id.as_str()).collect::<Vec<_>>(),
        vec!["root"]
    );

    // Context plan flows bottom-up: mid receives handoffs from leaf1, leaf2; root from mid, leaf3
    let mid_ctx = plan.context_plan.iter().find(|c| c.task_id == "mid").unwrap();
    assert_eq!(mid_ctx.upstream_handoff_task_ids, vec!["leaf1", "leaf2"]);
    let root_ctx = plan.context_plan.iter().find(|c| c.task_id == "root").unwrap();
    assert_eq!(root_ctx.upstream_handoff_task_ids, vec!["leaf3", "mid"]);
}

#[test]
fn hierarchy_guardrails_flag_exceeding_max_children_and_agent_depth() {
    let root = make_task("root", TaskStatus::Ready, IsolationMode::ReadOnly, &[]);
    let mut a1 = make_task("a1", TaskStatus::Backlog, IsolationMode::ReadOnly, &[]);
    a1.created_by_type = TaskAuthorType::Agent;
    let a2 = make_task("a2", TaskStatus::Backlog, IsolationMode::ReadOnly, &[]);
    let a3 = make_task("a3", TaskStatus::Backlog, IsolationMode::ReadOnly, &[]);
    let a4 = make_task("a4", TaskStatus::Backlog, IsolationMode::ReadOnly, &[]);
    let mut grand = make_task("grand", TaskStatus::Backlog, IsolationMode::ReadOnly, &[]);
    grand.created_by_type = TaskAuthorType::Agent;

    let edges = vec![
        make_edge("root", "a1", EdgeKind::HardDependency),
        make_edge("root", "a2", EdgeKind::HardDependency),
        make_edge("root", "a3", EdgeKind::HardDependency),
        make_edge("root", "a4", EdgeKind::HardDependency),
        make_edge("a1", "grand", EdgeKind::HardDependency),
    ];

    let opts = CompileOptions {
        entry_task_ids: vec!["root".to_string()],
        max_parallel_per_wave: None,
        include_pinned_context: true,
    };

    let plan = compile_workflow(&[root, a1, a2, a3, a4, grand], &edges, &["root".to_string()], &opts)
        .unwrap();
    assert!(plan.has_errors);
    assert!(
        plan.diagnostics
            .iter()
            .any(|d| d.code == "HIERARCHY_MAX_CHILDREN_EXCEEDED")
    );
    assert!(
        plan.diagnostics
            .iter()
            .any(|d| d.code == "AGENT_SUBTASK_DEPTH_EXCEEDED")
    );
}

#[test]
fn context_packet_with_hierarchy_updates_fields_tokens_and_hash() {
    let task = make_task("leaf-1", TaskStatus::Ready, IsolationMode::GitWorktree, &["src/**"]);
    let base = build_context_packet(&task, Some("run-1"), &[], vec![], vec![], vec![], None);
    let base_sha = base.packet_sha256.clone();
    let base_tokens = base.total_estimated_tokens;

    let ancestors = vec![AncestorContextSlice {
        task_id: "root".to_string(),
        title: "Root Goal".to_string(),
        description: "Build auth + billing cleanly".to_string(),
        decomposition_summary: Some("Split into Auth and Billing leaves".to_string()),
        shared_conversation_id: Some("conv-parent-1".to_string()),
    }];
    let siblings = vec![SiblingTaskSlice {
        task_id: "leaf-2".to_string(),
        title: "Billing Leaf".to_string(),
        status: TaskStatus::Ready,
        write_scope: vec!["src/billing/**".to_string()],
        handoff_summary: Some("Schema drafted".to_string()),
    }];

    let enriched_a = base.clone().with_hierarchy(
        ancestors.clone(),
        siblings.clone(),
        Some("conv-parent-1".to_string()),
        Some("group:root".to_string()),
    );
    let enriched_b = base.with_hierarchy(
        ancestors,
        siblings,
        Some("conv-parent-1".to_string()),
        Some("group:root".to_string()),
    );

    assert_eq!(enriched_a.ancestor_chain.len(), 1);
    assert_eq!(enriched_a.sibling_tasks.len(), 1);
    assert_eq!(
        enriched_a.shared_conversation_id.as_deref(),
        Some("conv-parent-1")
    );
    assert_eq!(
        enriched_a.shared_context_group.as_deref(),
        Some("group:root")
    );
    assert!(enriched_a.total_estimated_tokens > base_tokens);
    assert_ne!(enriched_a.packet_sha256, base_sha);
    assert_eq!(enriched_a.packet_sha256, enriched_b.packet_sha256);
    assert_eq!(
        enriched_a.total_estimated_tokens,
        enriched_b.total_estimated_tokens
    );
}

#[test]
fn score_doc_relevance_ignores_volatile_bookkeeping_metadata_and_keeps_semantic_keys() {
    let mut task = make_task("t-meta", TaskStatus::Ready, IsolationMode::GitWorktree, &[]);
    task.metadata = serde_json::json!({
        "decomposition_summary": "mentions billing and auth",
        "human_supplements": [{"note": "please check billing"}],
        "shared_conversation_id": "conv-billing-123",
        "area": "storage"
    });

    let billing_doc = MasterContextDoc {
        id: "doc-billing".to_string(),
        workspace_id: "ws-1".to_string(),
        slug: "billing".to_string(),
        title: "Billing Rules".to_string(),
        content: "Billing details".to_string(),
        version: 1,
        pinned: false,
        tags: vec!["billing".to_string()],
        updated_by: "human".to_string(),
        created_at: Utc::now(),
        updated_at: Utc::now(),
    };
    let storage_doc = MasterContextDoc {
        id: "doc-storage".to_string(),
        workspace_id: "ws-1".to_string(),
        slug: "storage".to_string(),
        title: "Storage Guide".to_string(),
        content: "Storage details".to_string(),
        version: 1,
        pinned: false,
        tags: vec!["storage".to_string()],
        updated_by: "human".to_string(),
        created_at: Utc::now(),
        updated_at: Utc::now(),
    };

    assert_eq!(score_doc_relevance(&billing_doc, &task), 0);
    assert_eq!(score_doc_relevance(&storage_doc, &task), 50);
}

#[test]
fn with_hierarchy_budgeted_deduplicates_upstream_and_bounds_tokens() {
    let task = make_task("leaf-1", TaskStatus::Ready, IsolationMode::GitWorktree, &["src/**"]);
    let base = build_context_packet(
        &task,
        Some("run-1"),
        &[],
        vec![UpstreamHandoffSlice {
            task_id: "sib-1".to_string(),
            task_title: "Sibling 1".to_string(),
            edge_kind: EdgeKind::SoftContext,
            diff_summary: None,
            handoff_summary: Some("Upstream handoff summary".to_string()),
        }],
        vec![],
        vec![],
        Some(300),
    );

    let big_text = "x".repeat(4000);
    let ancestors = vec![
        AncestorContextSlice {
            task_id: "root".to_string(),
            title: "Root".to_string(),
            description: big_text.clone(),
            decomposition_summary: Some(big_text.clone()),
            shared_conversation_id: None,
        },
        AncestorContextSlice {
            task_id: "parent".to_string(),
            title: "Parent".to_string(),
            description: big_text.clone(),
            decomposition_summary: Some(big_text.clone()),
            shared_conversation_id: Some("conv-p".to_string()),
        },
    ];
    let siblings = vec![
        SiblingTaskSlice {
            task_id: "sib-1".to_string(),
            title: "Sibling 1".to_string(),
            status: TaskStatus::Done,
            write_scope: vec![],
            handoff_summary: Some("Upstream handoff summary".to_string()),
        },
        SiblingTaskSlice {
            task_id: "sib-2".to_string(),
            title: "Sibling 2".to_string(),
            status: TaskStatus::Done,
            write_scope: vec![],
            handoff_summary: Some(big_text),
        },
    ];

    let bounded = base.with_hierarchy_budgeted(
        ancestors,
        siblings,
        Some("conv-p".to_string()),
        Some("parent".to_string()),
        Some(300),
    );

    // sib-1's handoff duplicates upstream_handoffs so it must be deduplicated
    let sib1 = bounded
        .sibling_tasks
        .iter()
        .find(|s| s.task_id == "sib-1")
        .unwrap();
    assert!(sib1.handoff_summary.is_none());

    // Overall tokens should stay strictly bounded near/under budget
    assert!(
        bounded.total_estimated_tokens <= 340,
        "expected compacted hierarchy tokens <= 340, got {}",
        bounded.total_estimated_tokens
    );
    assert_eq!(bounded.ancestor_chain.len(), 2);
    assert_eq!(bounded.ancestor_chain[1].task_id, "parent");
}

#[test]
fn preview_worktree_branches_and_readable_diagnostics_preserve_determinism() {
    let root_id = "11111111-aaaa-4bbb-8ccc-000000000001";
    let wt_a_id = "22222222-aaaa-4bbb-8ccc-000000000002";
    let wt_b_id = "33333333-aaaa-4bbb-8ccc-000000000003";
    let sl_empty_id = "44444444-aaaa-4bbb-8ccc-000000000004";
    let sl_overlap_id = "55555555-aaaa-4bbb-8ccc-000000000005";
    let done_id = "66666666-aaaa-4bbb-8ccc-000000000006";
    let cancelled_id = "77777777-aaaa-4bbb-8ccc-000000000007";

    let mut root = make_task(root_id, TaskStatus::Ready, IsolationMode::ReadOnly, &[]);
    root.title = "Release Rollup".to_string();
    root.priority = 100;

    let mut wt_a = make_task(wt_a_id, TaskStatus::Backlog, IsolationMode::GitWorktree, &["crates/core/**"]);
    wt_a.title = "Worktree Alpha".to_string();
    wt_a.priority = 90;

    let mut wt_b = make_task(wt_b_id, TaskStatus::Backlog, IsolationMode::GitWorktree, &["crates/core/src/compiler.rs"]);
    wt_b.title = "Worktree Beta".to_string();
    wt_b.priority = 80;

    let mut sl_empty = make_task(sl_empty_id, TaskStatus::Backlog, IsolationMode::SharedLock, &[]);
    sl_empty.title = "Shared Lock Wildcard".to_string();
    sl_empty.priority = 70;

    let mut sl_overlap = make_task(sl_overlap_id, TaskStatus::Backlog, IsolationMode::SharedLock, &["web/**"]);
    sl_overlap.title = "Shared Lock Web".to_string();
    sl_overlap.priority = 60;

    let mut done_leaf = make_task(done_id, TaskStatus::Done, IsolationMode::ReadOnly, &[]);
    done_leaf.title = "Already Finished".to_string();
    done_leaf.priority = 50;

    let mut cancelled_leaf = make_task(cancelled_id, TaskStatus::Cancelled, IsolationMode::ReadOnly, &[]);
    cancelled_leaf.title = "Cancelled Draft".to_string();

    let tasks = vec![root, wt_a, wt_b, sl_empty, sl_overlap, done_leaf, cancelled_leaf];
    let edges = vec![
        make_edge(root_id, wt_a_id, EdgeKind::HardDependency),
        make_edge(root_id, wt_b_id, EdgeKind::HardDependency),
        make_edge(root_id, sl_empty_id, EdgeKind::HardDependency),
        make_edge(root_id, sl_overlap_id, EdgeKind::HardDependency),
        make_edge(root_id, done_id, EdgeKind::HardDependency),
        make_edge(root_id, cancelled_id, EdgeKind::HardDependency),
    ];

    let opts = CompileOptions {
        entry_task_ids: vec![root_id.to_string()],
        max_parallel_per_wave: None,
        include_pinned_context: true,
    };

    let plan = compile_workflow(&tasks, &edges, &[root_id.to_string()], &opts).unwrap();

    // Verify deterministic preview worktree_branch on GitWorktree lanes only
    for wave in &plan.waves {
        for lane in &wave.lanes {
            if lane.isolation_mode == IsolationMode::GitWorktree {
                let expected = format!("lokiro/w{}/{}", wave.wave_index, &lane.task_id[..8]);
                assert_eq!(lane.worktree_branch.as_deref(), Some(expected.as_str()));
            } else {
                assert_eq!(lane.worktree_branch, None);
            }
        }
    }

    // Verify readable "Title (short_id)" labels in diagnostics & barrier_reason without raw UUIDs
    let cancelled_diag = plan
        .diagnostics
        .iter()
        .find(|d| d.code == "CANCELLED_DOWNSTREAM_SKIPPED")
        .expect("CANCELLED_DOWNSTREAM_SKIPPED diagnostic");
    assert_eq!(cancelled_diag.task_ids, vec![cancelled_id]);
    assert!(cancelled_diag.message.contains("Cancelled Draft (77777777)"));
    assert!(cancelled_diag.message.contains("Release Rollup (11111111)"));
    assert!(!cancelled_diag.message.contains(cancelled_id));

    let done_diag = plan
        .diagnostics
        .iter()
        .find(|d| d.code == "DONE_TASK_SATISFIED")
        .expect("DONE_TASK_SATISFIED diagnostic");
    assert_eq!(done_diag.task_ids, vec![done_id]);
    assert!(done_diag.message.contains("Already Finished (66666666)"));
    assert!(!done_diag.message.contains(done_id));

    let empty_scope_diag = plan
        .diagnostics
        .iter()
        .find(|d| d.code == "EMPTY_WRITE_SCOPE_WILDCARD")
        .expect("EMPTY_WRITE_SCOPE_WILDCARD diagnostic");
    assert_eq!(empty_scope_diag.task_ids, vec![sl_empty_id]);
    assert!(empty_scope_diag.message.contains("Shared Lock Wildcard (44444444)"));
    assert!(!empty_scope_diag.message.contains(sl_empty_id));

    let wt_overlap_diag = plan
        .diagnostics
        .iter()
        .find(|d| d.code == "WORKTREE_MERGE_OVERLAP")
        .expect("WORKTREE_MERGE_OVERLAP diagnostic");
    assert_eq!(wt_overlap_diag.task_ids, vec![wt_a_id, wt_b_id]);
    assert!(wt_overlap_diag.message.contains("Worktree Alpha (22222222)"));
    assert!(wt_overlap_diag.message.contains("Worktree Beta (33333333)"));
    assert!(!wt_overlap_diag.message.contains(wt_a_id));

    let barrier_wave = plan
        .waves
        .iter()
        .find(|w| w.is_serial_barrier)
        .expect("serial barrier wave");
    let barrier_reason = barrier_wave.barrier_reason.as_deref().unwrap();
    assert!(
        barrier_reason.contains("Shared Lock Wildcard (44444444)")
            || barrier_reason.contains("Shared Lock Web (55555555)"),
        "unexpected barrier_reason: {barrier_reason}"
    );
    assert!(!barrier_reason.contains(sl_empty_id));
    assert!(!barrier_reason.contains(sl_overlap_id));

    let barrier_diag = plan
        .diagnostics
        .iter()
        .find(|d| d.code == "SERIAL_BARRIER_INSERTED")
        .expect("SERIAL_BARRIER_INSERTED diagnostic");
    assert_eq!(barrier_diag.message, barrier_reason);

    // Hierarchy error diagnostics also format readable titles and keep full task_ids
    let hierarchy_diag = plan
        .diagnostics
        .iter()
        .find(|d| d.code == "HIERARCHY_MAX_CHILDREN_EXCEEDED")
        .expect("HIERARCHY_MAX_CHILDREN_EXCEEDED diagnostic");
    assert!(hierarchy_diag.message.contains("Release Rollup (11111111)"));
    assert!(!hierarchy_diag.message.contains(root_id));
    assert_eq!(hierarchy_diag.task_ids[0], root_id);

    // Determinism: reversed inputs produce the exact same plan_hash
    let mut rev_tasks = tasks;
    rev_tasks.reverse();
    let mut rev_edges = edges;
    rev_edges.reverse();
    let plan2 = compile_workflow(&rev_tasks, &rev_edges, &[root_id.to_string()], &opts).unwrap();
    assert_eq!(plan.plan_hash, plan2.plan_hash);

    // Verify max_parallel_per_wave barrier_reason uses readable title
    let mp_opts = CompileOptions {
        entry_task_ids: vec![root_id.to_string()],
        max_parallel_per_wave: Some(1),
        include_pinned_context: true,
    };
    let mp_plan = compile_workflow(&rev_tasks, &rev_edges, &[root_id.to_string()], &mp_opts).unwrap();
    let deferred_wave = mp_plan
        .waves
        .iter()
        .find(|w| {
            w.barrier_reason
                .as_deref()
                .is_some_and(|r| r.contains("max_parallel_per_wave limit (1)"))
        })
        .expect("max_parallel_per_wave deferred wave");
    let deferred_reason = deferred_wave.barrier_reason.as_deref().unwrap();
    assert!(deferred_reason.contains("Worktree Beta (33333333)"));
    assert!(!deferred_reason.contains(wt_b_id));
}
