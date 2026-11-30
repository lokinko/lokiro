use chrono::{TimeZone, Utc};
use serde_json::json;

use lokiro_core::{
    ApprovalPolicy, CompileOptions, DiscoveryMode, DiscoveryPolicy, DiscussionChannel, EdgeKind,
    IsolationMode, LokiroError, MasterContextDoc, SenderType, TaskEdge, TaskNode, TaskStatus,
    UnmetUpstreamStrategy, UpstreamHandoffSlice, allowed_peers, build_context_packet, can_discover,
    can_direct_message, can_post_message, compile_workflow, compile_workflow_with_docs,
    remaining_budget, scopes_overlap,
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
        unmet_upstream_strategy: UnmetUpstreamStrategy::BlockAndWarn,
        max_parallel_per_wave: None,
        include_pinned_context: true,
    };

    let plan1 = compile_workflow(&tasks, &edges, &["a".to_string()], &opts).unwrap();
    assert!(!plan1.has_errors);
    assert_eq!(plan1.included_task_ids, vec!["a", "b", "c", "d"]);
    assert_eq!(plan1.waves.len(), 3);
    assert_eq!(plan1.waves[0].lanes.len(), 1);
    assert_eq!(plan1.waves[0].lanes[0].task_id, "a");
    assert_eq!(plan1.waves[1].lanes.len(), 2);
    assert!(!plan1.waves[1].is_serial_barrier);
    assert_eq!(plan1.waves[2].lanes.len(), 1);
    assert_eq!(plan1.waves[2].lanes[0].task_id, "d");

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
        unmet_upstream_strategy: UnmetUpstreamStrategy::BlockAndWarn,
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
fn mid_node_start_slicing_and_unmet_upstream_strategies() {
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

    // 1. BlockAndWarn: errors on unmet b -> c, skips cancelled e
    let opts_block = CompileOptions {
        entry_task_ids: vec!["c".to_string()],
        unmet_upstream_strategy: UnmetUpstreamStrategy::BlockAndWarn,
        max_parallel_per_wave: None,
        include_pinned_context: true,
    };
    let p_block = compile_workflow(&tasks, &edges, &["c".to_string()], &opts_block).unwrap();
    assert!(p_block.has_errors);
    assert_eq!(p_block.included_task_ids, vec!["c", "d"]);
    assert!(
        p_block
            .diagnostics
            .iter()
            .any(|d| d.code == "UNMET_UPSTREAM_DEPENDENCY")
    );
    assert!(
        p_block
            .diagnostics
            .iter()
            .any(|d| d.code == "CANCELLED_DOWNSTREAM_SKIPPED")
    );

    // 2. IncludeUpstream: pulls unmet ancestors a and b into the slice
    let opts_include = CompileOptions {
        unmet_upstream_strategy: UnmetUpstreamStrategy::IncludeUpstream,
        ..opts_block.clone()
    };
    let p_inc = compile_workflow(&tasks, &edges, &["c".to_string()], &opts_include).unwrap();
    assert!(!p_inc.has_errors);
    assert_eq!(p_inc.included_task_ids, vec!["a", "b", "c", "d"]);
    assert_eq!(p_inc.waves.len(), 4);
    assert!(
        p_inc
            .diagnostics
            .iter()
            .any(|d| d.code == "UPSTREAM_AUTO_INCLUDED")
    );

    // 3. IgnoreUpstream: keeps only [c, d], emits warning, has_errors = false
    let opts_ignore = CompileOptions {
        unmet_upstream_strategy: UnmetUpstreamStrategy::IgnoreUpstream,
        ..opts_block
    };
    let p_ign = compile_workflow(&tasks, &edges, &["c".to_string()], &opts_ignore).unwrap();
    assert!(!p_ign.has_errors);
    assert_eq!(p_ign.included_task_ids, vec!["c", "d"]);
    assert!(
        p_ign
            .diagnostics
            .iter()
            .any(|d| d.code == "UNMET_UPSTREAM_IGNORED")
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
        unmet_upstream_strategy: UnmetUpstreamStrategy::BlockAndWarn,
        max_parallel_per_wave: None,
        include_pinned_context: true,
    };

    let plan = compile_workflow(&[root.clone(), t1, t2, t3], &edges, &["root".to_string()], &opts)
        .unwrap();
    assert_eq!(plan.waves.len(), 3);
    // Wave 1: t1 (crates/core/**) and t3 (web/**) run in parallel
    assert!(!plan.waves[1].is_serial_barrier);
    let w1_ids: Vec<&str> = plan.waves[1].lanes.iter().map(|l| l.task_id.as_str()).collect();
    assert_eq!(w1_ids, vec!["t1", "t3"]);
    // Wave 2: t2 behind serial barrier
    assert!(plan.waves[2].is_serial_barrier);
    assert_eq!(plan.waves[2].lanes[0].task_id, "t2");
    assert!(
        plan.diagnostics
            .iter()
            .any(|d| d.code == "SERIAL_BARRIER_INSERTED")
    );

    // GitWorktree tasks with overlapping write_scope remain in the SAME wave with warning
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
    assert_eq!(wt_plan.waves[1].lanes.len(), 2);
    assert!(!wt_plan.waves[1].is_serial_barrier);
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
        unmet_upstream_strategy: UnmetUpstreamStrategy::BlockAndWarn,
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
        unmet_upstream_strategy: UnmetUpstreamStrategy::BlockAndWarn,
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
