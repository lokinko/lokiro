use chrono::{TimeZone, Utc};
use serde_json::json;

use lokiro_core::{
    AgentProvider, AgentTransport, AncestorContextSlice, ApprovalPolicy, CompileOptions, CompiledChannelSpec, DashboardQueryOptions, DiscoveryMode, DiscoveryPolicy, DiscussionChannel,
    EdgeKind, ExecutionOrder, FileLease, IsolationMode, LlmUsageRecord, LokiroError, MasterContextDoc, SenderType, SiblingTaskSlice, TaskAuthorType, TaskEdge, TaskNode, TaskStatus,
    UpstreamHandoffSlice, allowed_peers, analyze_context_cache_diagnostics, build_context_packet, build_dashboard_snapshot, can_direct_message, can_discover, can_post_message,
    compile_workflow, compile_workflow_with_docs, derive_prompt_cache_key, estimate_tokens, remaining_budget, render_layered_context_sections, sanitize_context_summary, score_doc_relevance, scopes_overlap, truncate_to_token_budget,
};

fn ts(sec: i64) -> chrono::DateTime<Utc> { Utc.timestamp_opt(1_700_000_000 + sec, 0).unwrap() }

fn make_task(id: &str, status: TaskStatus, isolation: IsolationMode, scope: &[&str]) -> TaskNode {
    TaskNode {
        id: id.to_string(), workspace_id: "ws-1".to_string(), title: format!("Task {id}"), description: format!("Description for {id}"), status, priority: 10,
        isolation_mode: isolation, approval_policy: ApprovalPolicy::None, discovery_policy: DiscoveryPolicy::default(),
        write_scope: scope.iter().map(|s| (*s).to_string()).collect(), read_scope: Vec::new(), context_doc_ids: Vec::new(), assigned_agent_id: None, preferred_provider: None,
        created_by_type: TaskAuthorType::Human, created_by_id: "human_director".to_string(), parent_task_id: None, kanban_column: "backlog".to_string(), position_x: 0.0,
        position_y: 0.0, version: 1, metadata: json!({}), created_at: ts(1), updated_at: ts(1),
    }
}

fn make_edge(from: &str, to: &str, kind: EdgeKind) -> TaskEdge {
    TaskEdge { id: format!("edge-{from}-{to}-{kind}"), workspace_id: "ws-1".to_string(), from_task_id: from.to_string(), to_task_id: to.to_string(), kind, condition: None, created_at: ts(1) }
}

#[test]
fn diamond_dag_compiles_deterministically() {
    let tasks = vec![
        make_task("d", TaskStatus::Backlog, IsolationMode::SharedLock, &["crates/d/**"]), make_task("b", TaskStatus::Backlog, IsolationMode::SharedLock, &["crates/b/**"]),
        make_task("c", TaskStatus::Backlog, IsolationMode::SharedLock, &["crates/c/**"]), make_task("a", TaskStatus::Ready, IsolationMode::SharedLock, &["crates/a/**"]),
    ];
    let edges = vec![make_edge("b", "d", EdgeKind::HardDependency), make_edge("a", "b", EdgeKind::HardDependency), make_edge("c", "d", EdgeKind::ArtifactHandoff), make_edge("a", "c", EdgeKind::HardDependency)];

    let opts = CompileOptions { entry_task_ids: vec!["a".to_string()], include_pinned_context: true };

    let plan1 = compile_workflow(&tasks, &edges, &["a".to_string()], &opts).unwrap();
    assert!(!plan1.has_errors);
    assert_eq!(plan1.execution_order, ExecutionOrder::BottomUp);
    assert_eq!(plan1.included_task_ids, vec!["a", "b", "c", "d"]);
    assert_eq!(plan1.leaf_task_ids, vec!["d"]);
    assert_eq!(plan1.human_confirm_task_ids, vec!["d"]);
    // Unified Bottom-Up DAG order: d (leaf), then [b, c], then a (root)
    assert_eq!(plan1.tasks.len(), 4);
    assert_eq!(plan1.tasks[0].task_id, "d");
    assert!(plan1.tasks[0].is_leaf);
    assert!(plan1.tasks[0].requires_human_confirmation);
    assert!(plan1.tasks[0].depends_on_task_ids.is_empty());
    assert_eq!(plan1.tasks[1].task_id, "b");
    assert_eq!(plan1.tasks[1].depends_on_task_ids, vec!["d"]);
    assert_eq!(plan1.tasks[2].task_id, "c");
    assert_eq!(plan1.tasks[2].depends_on_task_ids, vec!["d"]);
    assert_eq!(plan1.tasks[3].task_id, "a");
    assert_eq!(plan1.tasks[3].depends_on_task_ids, vec!["b", "c"]);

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
        make_task("a", TaskStatus::Ready, IsolationMode::ReadOnly, &[]), make_task("b", TaskStatus::Backlog, IsolationMode::ReadOnly, &[]),
        make_task("c", TaskStatus::Backlog, IsolationMode::ReadOnly, &[]), make_task("d", TaskStatus::Backlog, IsolationMode::ReadOnly, &[]),
    ];
    let edges = vec![make_edge("a", "b", EdgeKind::HardDependency), make_edge("b", "c", EdgeKind::HardDependency), make_edge("c", "b", EdgeKind::HardDependency), make_edge("c", "d", EdgeKind::HardDependency)];
    let opts = CompileOptions { entry_task_ids: vec!["a".to_string()], include_pinned_context: true };

    let err = compile_workflow(&tasks, &edges, &["a".to_string()], &opts).unwrap_err();
    match err {
        LokiroError::CycleDetected(path) => { assert_eq!(path, vec!["b", "c", "b"]); }
        other => panic!("expected CycleDetected, got {other:?}"),
    }
}

#[test]
fn subtree_slicing_skips_cancelled_and_confirms_all_leaves() {
    let tasks = vec![
        make_task("a", TaskStatus::Backlog, IsolationMode::SharedLock, &["a/**"]), make_task("b", TaskStatus::Backlog, IsolationMode::SharedLock, &["b/**"]),
        make_task("c", TaskStatus::Ready, IsolationMode::SharedLock, &["c/**"]), make_task("d", TaskStatus::Backlog, IsolationMode::SharedLock, &["d/**"]), make_task("e", TaskStatus::Cancelled, IsolationMode::SharedLock, &["e/**"]),
    ];
    let edges = vec![make_edge("a", "b", EdgeKind::HardDependency), make_edge("b", "c", EdgeKind::HardDependency), make_edge("c", "d", EdgeKind::HardDependency), make_edge("c", "e", EdgeKind::HardDependency)];

    let opts = CompileOptions { entry_task_ids: vec!["c".to_string()], include_pinned_context: true };
    let plan = compile_workflow(&tasks, &edges, &["c".to_string()], &opts).unwrap();
    assert!(!plan.has_errors);
    assert_eq!(plan.included_task_ids, vec!["c", "d"]);
    assert_eq!(plan.leaf_task_ids, vec!["d"]);
    assert_eq!(plan.human_confirm_task_ids, vec!["d"]);
    assert_eq!(plan.tasks.len(), 2);
    assert_eq!(plan.tasks[0].task_id, "d");
    assert!(plan.tasks[0].depends_on_task_ids.is_empty());
    assert_eq!(plan.tasks[1].task_id, "c");
    assert_eq!(plan.tasks[1].depends_on_task_ids, vec!["d"]);
    assert!(plan.diagnostics.iter().any(|d| d.code == "CANCELLED_DOWNSTREAM_SKIPPED"));
    assert!(plan.diagnostics.iter().any(|d| d.code == "LEAF_HUMAN_CONFIRMATION_ENABLED"));
}

#[test]
fn write_scope_overlap_warns_on_concurrent_worktrees_without_serial_barriers() {
    // Verify scopes_overlap predicate directly
    assert!(scopes_overlap(&["crates/lokiro-core/**".to_string()], &["crates/lokiro-core/src/compiler.rs".to_string()]));
    assert!(scopes_overlap(&["src/**".to_string()], &["src/api/*".to_string()]));
    assert!(!scopes_overlap(&["crates/lokiro-core/**".to_string()], &["crates/lokiro-store/**".to_string()]));
    assert!(!scopes_overlap(&["crates/lokiro-core/src/a.rs".to_string()], &["crates/lokiro-core/src/b.rs".to_string()]));
    assert!(!scopes_overlap(&["crates/core/**".to_string()], &["crates/core-extra/**".to_string()]));

    // Overlapping SharedLock tasks remain directly in the DAG plan (guarded at runtime by file leases)
    let mut root = make_task("root", TaskStatus::Ready, IsolationMode::ReadOnly, &[]);
    root.priority = 100;
    let mut t1 = make_task("t1", TaskStatus::Backlog, IsolationMode::SharedLock, &["crates/core/**"]);
    t1.priority = 50;
    let mut t2 = make_task("t2", TaskStatus::Backlog, IsolationMode::SharedLock, &["crates/core/src/model.rs"]);
    t2.priority = 40;
    let mut t3 = make_task("t3", TaskStatus::Backlog, IsolationMode::SharedLock, &["web/**"]);
    t3.priority = 30;

    let edges = vec![make_edge("root", "t1", EdgeKind::HardDependency), make_edge("root", "t2", EdgeKind::HardDependency), make_edge("root", "t3", EdgeKind::HardDependency)];

    let opts = CompileOptions { entry_task_ids: vec!["root".to_string()], include_pinned_context: true };

    let plan = compile_workflow(&[root.clone(), t1, t2, t3], &edges, &["root".to_string()], &opts).unwrap();
    let ordered_ids: Vec<&str> = plan.tasks.iter().map(|t| t.task_id.as_str()).collect();
    assert_eq!(ordered_ids, vec!["t1", "t2", "t3", "root"]);
    assert!(!plan.diagnostics.iter().any(|d| d.code == "SERIAL_BARRIER_INSERTED"));

    // Concurrent GitWorktree tasks (same depth or independent branches) with overlapping write_scope emit WORKTREE_MERGE_OVERLAP
    let w1 = make_task("w1", TaskStatus::Backlog, IsolationMode::GitWorktree, &["crates/core/**"]);
    let w2 = make_task("w2", TaskStatus::Backlog, IsolationMode::GitWorktree, &["crates/core/src/compiler.rs"]);
    let wt_edges = vec![make_edge("root", "w1", EdgeKind::HardDependency), make_edge("root", "w2", EdgeKind::HardDependency)];
    let wt_plan = compile_workflow(&[root, w1, w2], &wt_edges, &["root".to_string()], &opts).unwrap();
    assert_eq!(wt_plan.tasks.len(), 3);
    assert_eq!(wt_plan.tasks[2].task_id, "root");
    assert_eq!(wt_plan.tasks[2].depends_on_task_ids, vec!["w1", "w2"]);
    assert!(wt_plan.diagnostics.iter().any(|d| d.code == "WORKTREE_MERGE_OVERLAP"));
}

#[test]
fn discovery_isolation_visibility_and_message_budgets() {
    let mut t_iso = make_task("iso", TaskStatus::Ready, IsolationMode::ReadOnly, &[]);
    t_iso.discovery_policy = DiscoveryPolicy { mode: DiscoveryMode::Isolated, ..Default::default() };

    let mut t_updown = make_task("updown", TaskStatus::Backlog, IsolationMode::ReadOnly, &[]);
    t_updown.discovery_policy = DiscoveryPolicy { mode: DiscoveryMode::UpDownOnly, max_messages_per_run: 5, allow_direct_peer_messaging: true, ..Default::default() };

    let mut t_wide = make_task("w1", TaskStatus::Backlog, IsolationMode::ReadOnly, &[]);
    t_wide.discovery_policy = DiscoveryPolicy { mode: DiscoveryMode::WorkspaceWide, max_messages_per_run: 3, ..Default::default() };

    let mut t_scoped = make_task("w2", TaskStatus::Backlog, IsolationMode::ReadOnly, &[]);
    t_scoped.discovery_policy = DiscoveryPolicy { mode: DiscoveryMode::ChannelScoped, allowed_channels: vec!["backend-sync".to_string()], allowed_peer_ids: vec!["w1".to_string()], max_messages_per_run: 2, ..Default::default() };

    let edges = vec![make_edge("iso", "updown", EdgeKind::HardDependency), make_edge("updown", "w1", EdgeKind::HardDependency), make_edge("updown", "w2", EdgeKind::HardDependency)];
    let opts = CompileOptions { entry_task_ids: vec!["iso".to_string()], include_pinned_context: true };

    let plan = compile_workflow(&[t_iso.clone(), t_updown.clone(), t_wide.clone(), t_scoped.clone()], &edges, &["iso".to_string()], &opts).unwrap();

    // Isolated sees nobody
    assert!(allowed_peers(&plan, "iso").is_empty());
    assert!(!can_discover(&plan, "iso", "updown"));

    // UpDownOnly sees immediate neighbors only
    assert!(can_discover(&plan, "updown", "iso"));
    assert!(can_discover(&plan, "updown", "w1"));
    assert!(can_discover(&plan, "updown", "w2"));
    assert!(can_direct_message(&t_updown, "w1", Some(&plan)).is_ok());

    // WorkspaceWide sees all other included tasks and only workspace:run + task:{id} channels
    assert!(can_discover(&plan, "w1", "w2"));
    assert!(can_discover(&plan, "w1", "updown"));
    assert!(can_discover(&plan, "w1", "iso"));
    let wide_vis = plan.visibility_matrix.iter().find(|v| v.task_id == "w1").unwrap();
    assert_eq!(wide_vis.visible_channels, vec!["task:w1", "workspace:run"]);

    // ChannelScoped sees explicit allowed_peer_ids w1, NOT iso
    assert!(can_discover(&plan, "w2", "w1"));
    assert!(!can_discover(&plan, "w2", "iso"));

    // Legacy discovery_policy JSON compatibility maps old value onto UpDownOnly
    let legacy_policy: DiscoveryPolicy = serde_json::from_str(
        r#"{"mode":"same_wave","allowed_peer_ids":[],"allowed_channels":[],"max_messages_per_run":10,"allow_direct_peer_messaging":false}"#
    ).unwrap();
    assert_eq!(legacy_policy.mode, DiscoveryMode::UpDownOnly);

    // Message budget evaluation & HumanDirector bypass
    let channel = DiscussionChannel {
        id: "ch-1".to_string(), workspace_id: "ws-1".to_string(), run_id: Some("run-1".to_string()), name: "backend-sync".to_string(), topic: "Sync".to_string(), participant_task_ids: vec!["w2".to_string()], message_budget: 2, created_at: ts(1),
    };
    assert_eq!(remaining_budget(2, 1), 1);
    assert_eq!(can_post_message(&channel, Some(&t_scoped), SenderType::Agent, 0, 0).unwrap(), 1);
    assert_eq!(can_post_message(&channel, Some(&t_scoped), SenderType::Agent, 1, 1).unwrap(), 0);
    let err = can_post_message(&channel, Some(&t_scoped), SenderType::Agent, 2, 2).unwrap_err();
    assert!(matches!(err, LokiroError::PolicyViolation(_)));

    // HumanDirector always bypasses budget
    assert!(can_post_message(&channel, None, SenderType::HumanDirector, 999, 999).is_ok());
}

#[test]
fn context_packet_slicing_respects_pinned_scoring_and_budget() {
    let mut task = make_task("t1", TaskStatus::Ready, IsolationMode::SharedLock, &["crates/lokiro-core/**"]);
    task.context_doc_ids = vec!["doc-explicit".to_string()];

    let docs = vec![
        MasterContextDoc {
            id: "doc-pinned".to_string(), workspace_id: "ws-1".to_string(), slug: "invariants".to_string(), title: "Invariants".to_string(),
            content: "Always obey WAL.".to_string(), version: 1, pinned: true, tags: vec![], updated_by: "human".to_string(), created_at: ts(1), updated_at: ts(1),
        },
        MasterContextDoc {
            id: "doc-explicit".to_string(), workspace_id: "ws-1".to_string(), slug: "api".to_string(), title: "API".to_string(), content: "Use rmcp 3.12.".to_string(),
            version: 1, pinned: false, tags: vec![], updated_by: "human".to_string(), created_at: ts(1), updated_at: ts(1),
        },
        MasterContextDoc {
            id: "doc-tagged".to_string(), workspace_id: "ws-1".to_string(), slug: "core-guide".to_string(), title: "Core Guide".to_string(), content: "x".repeat(400),
            version: 1, pinned: false, tags: vec!["lokiro-core".to_string()], updated_by: "human".to_string(), created_at: ts(1), updated_at: ts(1),
        },
    ];

    let plan = compile_workflow_with_docs(&[task.clone()], &[], &docs, &["t1".to_string()], &CompileOptions { entry_task_ids: vec!["t1".to_string()], include_pinned_context: true }).unwrap();
    assert_eq!(plan.context_plan[0].pinned_doc_ids, vec!["doc-pinned"]);
    assert_eq!(plan.context_plan[0].doc_ids, vec!["doc-explicit", "doc-tagged"]);

    let packet = build_context_packet(
        &task, Some("run-1"), &docs,
        vec![UpstreamHandoffSlice {
            task_id: "t0".to_string(), task_title: "T0".to_string(), edge_kind: EdgeKind::HardDependency, diff_summary: None, handoff_summary: Some("Done".to_string()),
        }],
        vec![], vec![], Some(50),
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

    let edges = vec![make_edge("root", "mid", EdgeKind::HardDependency), make_edge("root", "leaf3", EdgeKind::HardDependency), make_edge("mid", "leaf1", EdgeKind::HardDependency), make_edge("mid", "leaf2", EdgeKind::HardDependency)];

    let opts = CompileOptions { entry_task_ids: vec!["root".to_string()], include_pinned_context: true };

    let plan = compile_workflow(&[root, mid, leaf1, leaf2, leaf3], &edges, &["root".to_string()], &opts).unwrap();

    assert!(!plan.has_errors);
    assert_eq!(plan.execution_order, ExecutionOrder::BottomUp);
    assert_eq!(plan.leaf_task_ids, vec!["leaf1", "leaf2", "leaf3"]);
    assert_eq!(plan.human_confirm_task_ids, vec!["leaf1", "leaf2", "leaf3"]);

    // Bottom-Up DAG order: leaves (leaf1, leaf2, leaf3), then mid, then root
    let ordered_ids: Vec<&str> = plan.tasks.iter().map(|t| t.task_id.as_str()).collect();
    assert_eq!(ordered_ids, vec!["leaf1", "leaf2", "leaf3", "mid", "root"]);
    assert!(plan.tasks[0..3].iter().all(|t| t.is_leaf && t.requires_human_confirmation && t.depends_on_task_ids.is_empty()));
    assert_eq!(plan.tasks[3].task_id, "mid");
    assert!(!plan.tasks[3].is_leaf);
    assert_eq!(plan.tasks[3].depends_on_task_ids, vec!["leaf1", "leaf2"]);
    assert_eq!(plan.tasks[4].task_id, "root");
    assert!(!plan.tasks[4].is_leaf);
    assert_eq!(plan.tasks[4].depends_on_task_ids, vec!["leaf3", "mid"]);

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
        make_edge("root", "a1", EdgeKind::HardDependency), make_edge("root", "a2", EdgeKind::HardDependency), make_edge("root", "a3", EdgeKind::HardDependency),
        make_edge("root", "a4", EdgeKind::HardDependency), make_edge("a1", "grand", EdgeKind::HardDependency),
    ];

    let opts = CompileOptions { entry_task_ids: vec!["root".to_string()], include_pinned_context: true };

    let plan = compile_workflow(&[root, a1, a2, a3, a4, grand], &edges, &["root".to_string()], &opts).unwrap();
    assert!(plan.has_errors);
    assert!(plan.diagnostics.iter().any(|d| d.code == "HIERARCHY_MAX_CHILDREN_EXCEEDED"));
    assert!(plan.diagnostics.iter().any(|d| d.code == "AGENT_SUBTASK_DEPTH_EXCEEDED"));
}

#[test]
fn context_packet_with_hierarchy_updates_fields_tokens_and_hash() {
    let task = make_task("leaf-1", TaskStatus::Ready, IsolationMode::GitWorktree, &["src/**"]);
    let base = build_context_packet(&task, Some("run-1"), &[], vec![], vec![], vec![], None);
    let base_sha = base.packet_sha256.clone();
    let base_tokens = base.total_estimated_tokens;

    let ancestors = vec![AncestorContextSlice {
        task_id: "root".to_string(), title: "Root Goal".to_string(), description: "Build auth + billing cleanly".to_string(),
        decomposition_summary: Some("Split into Auth and Billing leaves".to_string()), shared_conversation_id: Some("conv-parent-1".to_string()),
    }];
    let siblings = vec![SiblingTaskSlice {
        task_id: "leaf-2".to_string(), title: "Billing Leaf".to_string(), status: TaskStatus::Ready, write_scope: vec!["src/billing/**".to_string()], handoff_summary: Some("Schema drafted".to_string()),
    }];

    let enriched_a = base.clone().with_hierarchy(ancestors.clone(), siblings.clone(), Some("conv-parent-1".to_string()), Some("group:root".to_string()));
    let enriched_b = base.with_hierarchy(ancestors, siblings, Some("conv-parent-1".to_string()), Some("group:root".to_string()));

    assert_eq!(enriched_a.ancestor_chain.len(), 1);
    assert_eq!(enriched_a.sibling_tasks.len(), 1);
    assert_eq!(enriched_a.shared_conversation_id.as_deref(), Some("conv-parent-1"));
    assert_eq!(enriched_a.shared_context_group.as_deref(), Some("group:root"));
    assert!(enriched_a.total_estimated_tokens > base_tokens);
    assert_ne!(enriched_a.packet_sha256, base_sha);
    assert_eq!(enriched_a.packet_sha256, enriched_b.packet_sha256);
    assert_eq!(enriched_a.total_estimated_tokens, enriched_b.total_estimated_tokens);
}

#[test]
fn context_packet_enforces_full_section_budget_with_utf8_safety() {
    let mut task = make_task("leaf-budget", TaskStatus::Ready, IsolationMode::GitWorktree, &["crates/lokiro-core/**"]);
    task.context_doc_ids = vec!["doc-scoped-huge".to_string()];

    let docs = vec![
        MasterContextDoc {
            id: "doc-pinned-huge".to_string(), workspace_id: "ws-1".to_string(), slug: "01-architecture".to_string(), title: "核心架构规范".to_string(),
            content: "中文架构说明🚀".repeat(200), version: 1, pinned: true, tags: vec![], updated_by: "human".to_string(), created_at: ts(1), updated_at: ts(1),
        },
        MasterContextDoc {
            id: "doc-scoped-huge".to_string(), workspace_id: "ws-1".to_string(), slug: "02-scoped".to_string(), title: "Scoped Guide".to_string(),
            content: "Scoped content ".repeat(300), version: 1, pinned: false, tags: vec!["lokiro-core".to_string()], updated_by: "human".to_string(), created_at: ts(1), updated_at: ts(1),
        },
    ];

    let handoffs = vec![UpstreamHandoffSlice {
        task_id: "up-1".to_string(), task_title: "Upstream Core Parser".to_string(), edge_kind: EdgeKind::ArtifactHandoff, diff_summary: Some("diff --git a/src/lib.rs b/src/lib.rs ".repeat(120)), handoff_summary: Some("已完成核心解析器优化🎯".repeat(120)),
    }];

    let leases = vec![FileLease {
        id: "lease-1".to_string(), workspace_id: "ws-1".to_string(), run_id: Some("run-1".to_string()), task_id: "leaf-other".to_string(), agent_id: "agent-other".to_string(),
        glob_pattern: "crates/lokiro-server/src/orchestrator.rs".to_string(), exclusive: true, acquired_at: ts(1), expires_at: ts(600),
    }];

    let channels = vec![CompiledChannelSpec {
        name: "core-sync".to_string(), topic: "Synchronize core schema invariants".to_string(), participant_task_ids: vec!["leaf-budget".to_string()], message_budget: 10,
    }];

    let budget = 240usize;
    let packet = build_context_packet(&task, Some("run-1"), &docs, handoffs, leases, channels, Some(budget));
    assert!(packet.total_estimated_tokens <= budget, "base packet exceeded budget: {} > {}", packet.total_estimated_tokens, budget);
    assert_eq!(packet.total_estimated_tokens, packet.section_tokens.total());

    // Now attach large ancestors and siblings via with_hierarchy — must remain strictly <= budget.
    let ancestors = vec![AncestorContextSlice {
        task_id: "parent-1".to_string(), title: "Parent Root Goal".to_string(), description: "优化整个上下文与缓存流水线".repeat(80), decomposition_summary: Some("拆解为三个子任务".repeat(80)), shared_conversation_id: Some("conv-1".to_string()),
    }];
    let siblings = vec![SiblingTaskSlice {
        task_id: "sib-1".to_string(), title: "Sibling Runtime".to_string(), status: TaskStatus::Running, write_scope: vec!["crates/lokiro-runtime/**".to_string()], handoff_summary: Some("运行时变更详情".repeat(100)),
    }];

    let enriched = packet.with_hierarchy(ancestors, siblings, Some("conv-1".to_string()), Some("parent-1".to_string()));
    assert!(enriched.total_estimated_tokens <= budget, "enriched packet exceeded budget: {} > {}", enriched.total_estimated_tokens, budget);
    assert_eq!(enriched.total_estimated_tokens, enriched.section_tokens.total());
    // Ensure UTF-8 truncation helper never exceeds token limit on multi-byte strings
    let truncated = truncate_to_token_budget(&"汉字🔥测试".repeat(50), 15);
    assert!(estimate_tokens(&truncated) <= 15);
}

#[test]
fn stable_prefix_sha256_and_layered_render_stay_invariant_when_volatile_fields_change() {
    let task_a = make_task("leaf-a", TaskStatus::Ready, IsolationMode::GitWorktree, &["crates/a/**"]);
    let task_b = make_task("leaf-b", TaskStatus::Ready, IsolationMode::GitWorktree, &["crates/b/**"]);

    let doc1 = MasterContextDoc {
        id: "doc-1".to_string(), workspace_id: "44b13fa6-6df1-46a7-8768-0955d21c8f7d".to_string(), slug: "01-arch".to_string(), title: "Architecture".to_string(),
        content: "Workspace layout & invariants.".to_string(), version: 1, pinned: true, tags: vec![], updated_by: "human".to_string(), created_at: ts(1), updated_at: ts(1),
    };
    let doc2 = MasterContextDoc {
        id: "doc-2".to_string(), workspace_id: "44b13fa6-6df1-46a7-8768-0955d21c8f7d".to_string(), slug: "02-conventions".to_string(), title: "Conventions".to_string(),
        content: "Deterministic builds and tests.".to_string(), version: 1, pinned: true, tags: vec![], updated_by: "human".to_string(), created_at: ts(1), updated_at: ts(1),
    };

    let mut t_a = task_a;
    t_a.workspace_id = "44b13fa6-6df1-46a7-8768-0955d21c8f7d".to_string();
    let mut t_b = task_b;
    t_b.workspace_id = "44b13fa6-6df1-46a7-8768-0955d21c8f7d".to_string();

    let ancestor = AncestorContextSlice {
        task_id: "parent-root".to_string(), title: "Optimize KV-Cache".to_string(), description: "Separate stable prefix from volatile state.".to_string(),
        decomposition_summary: Some("Initial plan".to_string()), shared_conversation_id: Some("conv-1".to_string()),
    };

    let packet_1 = build_context_packet(
        &t_a, Some("run-111"),
        &[doc2.clone(), doc1.clone()], // reversed doc order
        vec![], vec![], vec![], None,
    ).with_hierarchy(
        vec![ancestor.clone()],
        vec![SiblingTaskSlice {
            task_id: "leaf-b".to_string(), title: "Task leaf-b".to_string(), status: TaskStatus::Ready, write_scope: vec!["crates/b/**".to_string()], handoff_summary: None,
        }],
        Some("conv-1".to_string()), Some("parent-root".to_string()),
    );

    let mut ancestor_updated_summary = ancestor;
    ancestor_updated_summary.decomposition_summary = Some("Updated later summary".to_string());
    let packet_2 = build_context_packet(
        &t_b,
        Some("run-222"), // different run_id
        &[doc1, doc2],
        vec![UpstreamHandoffSlice {
            task_id: "leaf-a".to_string(), task_title: "Task leaf-a".to_string(), edge_kind: EdgeKind::HardDependency, diff_summary: Some("+42 -3".to_string()), handoff_summary: Some("Completed leaf-a".to_string()),
        }],
        vec![FileLease {
            id: "lease-live".to_string(), workspace_id: "44b13fa6-6df1-46a7-8768-0955d21c8f7d".to_string(), run_id: Some("run-222".to_string()), task_id: "leaf-b".to_string(),
            agent_id: "agent-b".to_string(), glob_pattern: "crates/b/**".to_string(), exclusive: true, acquired_at: ts(10), expires_at: ts(300),
        }],
        vec![], None,
    ).with_hierarchy(
        vec![ancestor_updated_summary],
        vec![SiblingTaskSlice {
            task_id: "leaf-b".to_string(), title: "Task leaf-b".to_string(),
            status: TaskStatus::Done, // changed status!
            write_scope: vec!["crates/b/**".to_string()],
            handoff_summary: Some("Finished sibling work!".to_string()), // changed handoff!
        }],
        Some("conv-2".to_string()), Some("parent-root".to_string()),
    );

    assert!(packet_1.stable_prefix_sha256.is_some());
    assert_eq!(packet_1.stable_prefix_sha256, packet_2.stable_prefix_sha256, "stable_prefix_sha256 must stay byte-identical across run/lease/sibling status/handoff changes");
    assert_eq!(packet_1.prompt_cache_key, packet_2.prompt_cache_key);
    assert_ne!(packet_1.packet_sha256, packet_2.packet_sha256);

    let key = packet_1.prompt_cache_key.as_deref().unwrap();
    assert!(key.len() <= 64, "prompt_cache_key too long: {key}");
    assert!(key.starts_with("lokiro:44b13fa6:"));

    // Very long workspace IDs still produce <= 64 char deterministic cache key
    let long_key = derive_prompt_cache_key(&"w".repeat(120), packet_1.stable_prefix_sha256.as_deref().unwrap());
    assert!(long_key.len() <= 64);

    let (stable_1, volatile_1) = render_layered_context_sections(&packet_1);
    let (stable_2, volatile_2) = render_layered_context_sections(&packet_2);
    assert_eq!(stable_1, stable_2, "rendered stable_prefix must remain byte-identical");
    assert_ne!(volatile_1, volatile_2, "rendered volatile_delta must reflect live changes");
    assert!(volatile_2.contains("Finished sibling work!"));
    assert!(!stable_2.contains("Finished sibling work!"));
}

#[test]
fn sanitize_context_summary_filters_prompt_echoes_and_enforces_token_cap() {
    let pure_echo = "Lokiro Workspace `44b13fa6-6df1-46a7-8768-0955d21c8f7d` | MCP Server URL: `http://127.0.0.1:7420/mcp`\n\
                     Workflow Execution Order: Unified Bottom-Up\n\n\
                     ## Master Context\n\
                     (No pinned context docs)\n\n\
                     ## Inherited Ancestor & Parent Context\n\
                     - Inherited Parent Understanding: Lokiro Workspace `44b13fa6`";
    assert_eq!(sanitize_context_summary(pure_echo, 256), "");

    let exec_echo = "You are executing Lokiro workflow task `t1` (Run `r1`, Agent `a1`, Workspace `w1`).\n\
                     Working directory: `/repo`\n\
                     ## Task\n\
                     Title: Do something";
    assert_eq!(sanitize_context_summary(exec_echo, 256), "");

    let mixed = "Lokiro Workspace `ws-1` | MCP Server URL: `http://127.0.0.1:7420/mcp`\n\
                 Split optimization work into core, runtime, and server crates.";
    assert_eq!(sanitize_context_summary(mixed, 256), "Split optimization work into core, runtime, and server crates.");

    let long_clean = "Implemented context compaction and KV-cache diagnostics. ".repeat(40);
    let capped = sanitize_context_summary(&long_clean, 20);
    assert!(!capped.is_empty());
    assert!(estimate_tokens(&capped) <= 20);
}

#[test]
fn telemetry_diagnostics_classifies_all_three_cache_drop_causes_spikes_and_recommendations() {
    let t0 = ts(1_000);
    let make_rec = |id: &str,
                    step: u64, secs: i64, model: &str, uncached: u64, cache_read: u64,
                    tools: Vec<&str>| {
        let total_in = uncached + cache_read;
        LlmUsageRecord {
            id: id.to_string(), workspace_id: "ws-diag".to_string(), run_id: Some("run-1".to_string()), task_id: Some("task-1".to_string()),
            step_id: Some(format!("turn-{step}")), agent_id: Some("agent-1".to_string()), provider: AgentProvider::Antigravity,
            transport: AgentTransport::AntigravityConversation, model: model.to_string(), phase: "executing".to_string(), input_tokens: uncached,
            cache_read_tokens: cache_read, cache_write_tokens: 0, output_tokens: 1_000, thinking_tokens: 300, context_window: Some(1_000_000),
            context_used_tokens: Some(total_in + 1_000), ttft_ms: Some(400), streaming_ms: Some(1_500), duration_ms: 2_000, tool_calls_count: tools.len() as u64, tool_exec_ms: 100, cost_usd: None, cache_savings_usd: None, estimated: false,
            metadata: json!({ "conversation_id": "conv-diag-1", "step_index": step, "tool_names": tools }), created_at: t0 + chrono::Duration::seconds(secs),
        }
    };

    // Turn 1: cold start (20k uncached, 0 cached) -> total_in = 20k
    // Turn 2 (+10s, same model): warm hit + bulk read spike (+15k delta -> total_in = 35k, cache_read = 20k, uncached = 15k)
    // Turn 3 (+20s, model switch -> gemini-4-hydrogen-high): cache wiped! (cache_read = 0, uncached = 37k -> wasted = 35k, steady = 2k)
    // Turn 4 (+320s -> gap 300s > 240s, same model): idle TTL gap! (cache_read = 0, uncached = 39k -> wasted = 37k, steady = 2k)
    // Turn 5 (+335s -> gap 15s, same model): prefix invalidation! (cache_read = 5k, uncached = 36k -> total_in = 41k, delta = 2k, wasted = 34k, steady = 2k)
    // Turn 6 (+350s, same model): huge context growth to 150k (cache_read = 41k, uncached = 109k -> delta = 109k -> spike #2, NOT cache drop)
    let records = vec![
        make_rec("r1", 1, 0, "gemini-4-neon-high", 20_000, 0, vec!["read_file"]), make_rec("r2", 2, 10, "gemini-4-neon-high", 15_000, 20_000, vec!["read_file"]),
        make_rec("r3", 3, 20, "gemini-4-hydrogen-high", 37_000, 0, vec![]), make_rec("r4", 4, 320, "gemini-4-hydrogen-high", 39_000, 0, vec![]),
        make_rec("r5", 5, 335, "gemini-4-hydrogen-high", 36_000, 5_000, vec![]), make_rec("r6", 6, 350, "gemini-4-hydrogen-high", 109_000, 41_000, vec!["read_file"]),
    ];

    // Empty docs triggers EMPTY_MASTER_CONTEXT recommendation as well
    let diag = analyze_context_cache_diagnostics(&records, &[]);
    assert_eq!(diag.analyzed_sessions, 1);
    assert_eq!(diag.analyzed_turns, 6);
    assert_eq!(diag.cold_start_uncached_tokens, 20_000);
    assert_eq!(diag.cache_drops.model_switch_drops, 1);
    assert_eq!(diag.cache_drops.model_switch_wasted_tokens, 35_000);
    assert_eq!(diag.cache_drops.idle_ttl_gap_drops, 1);
    assert_eq!(diag.cache_drops.idle_ttl_gap_wasted_tokens, 37_000);
    assert_eq!(diag.cache_drops.prefix_invalidation_drops, 1);
    assert_eq!(diag.cache_drops.prefix_invalidation_wasted_tokens, 34_000);
    assert_eq!(diag.cache_drops.total_drops, 3);
    assert_eq!(diag.cache_drops.total_wasted_tokens, 106_000);
    assert_eq!(diag.mid_session_drop_uncached_tokens, 106_000);
    assert_eq!(diag.cold_start_uncached_tokens + diag.mid_session_drop_uncached_tokens + diag.steady_delta_uncached_tokens, diag.total_uncached_input_tokens);
    assert_eq!(diag.single_turn_spike_count, 2); // turn 2 (+15k) and turn 6 (+109k)
    assert_eq!(diag.max_single_turn_delta, 109_000);
    assert_eq!(diag.peak_context_tokens, 151_000);

    let codes: Vec<&str> = diag.recommendations.iter().map(|r| r.code.as_str()).collect();
    assert!(codes.contains(&"EMPTY_MASTER_CONTEXT"), "codes={codes:?}");
    assert!(codes.contains(&"DYNAMIC_MODEL_SWITCH_DROPS"), "codes={codes:?}");
    assert!(codes.contains(&"IDLE_TTL_CACHE_EXPIRY"), "codes={codes:?}");
    assert!(codes.contains(&"PREFIX_INVALIDATION_DROPS"), "codes={codes:?}");
    assert!(codes.contains(&"LONG_SESSION_COMPACTION"), "codes={codes:?}");
    assert!(codes.contains(&"CONTEXT_SPIKE_BURSTS"), "codes={codes:?}");

    // Verify build_dashboard_snapshot populates context_diagnostics automatically
    let snap = build_dashboard_snapshot("ws-diag", &records, &[], &[], &[], &[], &DashboardQueryOptions { range: "all".to_string(), now: Some(t0 + chrono::Duration::seconds(400)), ..Default::default() });
    let snap_diag = snap.context_diagnostics.expect("dashboard snapshot must include context_diagnostics");
    assert_eq!(snap_diag.cache_drops.total_drops, 3);
    assert_eq!(snap_diag.peak_context_tokens, 151_000);
}

#[test]
fn score_doc_relevance_ignores_volatile_bookkeeping_metadata_and_keeps_semantic_keys() {
    let mut task = make_task("t-meta", TaskStatus::Ready, IsolationMode::GitWorktree, &[]);
    task.metadata = serde_json::json!({ "decomposition_summary": "mentions billing and auth", "human_supplements": [{"note": "please check billing"}], "shared_conversation_id": "conv-billing-123", "area": "storage" });

    let billing_doc = MasterContextDoc {
        id: "doc-billing".to_string(), workspace_id: "ws-1".to_string(), slug: "billing".to_string(), title: "Billing Rules".to_string(),
        content: "Billing details".to_string(), version: 1, pinned: false, tags: vec!["billing".to_string()], updated_by: "human".to_string(), created_at: Utc::now(), updated_at: Utc::now(),
    };
    let storage_doc = MasterContextDoc {
        id: "doc-storage".to_string(), workspace_id: "ws-1".to_string(), slug: "storage".to_string(), title: "Storage Guide".to_string(),
        content: "Storage details".to_string(), version: 1, pinned: false, tags: vec!["storage".to_string()], updated_by: "human".to_string(), created_at: Utc::now(), updated_at: Utc::now(),
    };

    assert_eq!(score_doc_relevance(&billing_doc, &task), 0);
    assert_eq!(score_doc_relevance(&storage_doc, &task), 50);
}

#[test]
fn with_hierarchy_budgeted_deduplicates_upstream_and_bounds_tokens() {
    let task = make_task("leaf-1", TaskStatus::Ready, IsolationMode::GitWorktree, &["src/**"]);
    let base = build_context_packet(
        &task, Some("run-1"), &[],
        vec![UpstreamHandoffSlice {
            task_id: "sib-1".to_string(), task_title: "Sibling 1".to_string(), edge_kind: EdgeKind::SoftContext, diff_summary: None, handoff_summary: Some("Upstream handoff summary".to_string()),
        }],
        vec![], vec![], Some(300),
    );

    let big_text = "x".repeat(4000);
    let ancestors = vec![
        AncestorContextSlice { task_id: "root".to_string(), title: "Root".to_string(), description: big_text.clone(), decomposition_summary: Some(big_text.clone()), shared_conversation_id: None },
        AncestorContextSlice { task_id: "parent".to_string(), title: "Parent".to_string(), description: big_text.clone(), decomposition_summary: Some(big_text.clone()), shared_conversation_id: Some("conv-p".to_string()) },
    ];
    let siblings = vec![
        SiblingTaskSlice { task_id: "sib-1".to_string(), title: "Sibling 1".to_string(), status: TaskStatus::Done, write_scope: vec![], handoff_summary: Some("Upstream handoff summary".to_string()) },
        SiblingTaskSlice { task_id: "sib-2".to_string(), title: "Sibling 2".to_string(), status: TaskStatus::Done, write_scope: vec![], handoff_summary: Some(big_text) },
    ];

    let bounded = base.with_hierarchy_budgeted(ancestors, siblings, Some("conv-p".to_string()), Some("parent".to_string()), Some(300));

    // sib-1's handoff duplicates upstream_handoffs so it must be deduplicated
    let sib1 = bounded.sibling_tasks.iter().find(|s| s.task_id == "sib-1").unwrap();
    assert!(sib1.handoff_summary.is_none());

    // Overall tokens should stay strictly bounded near/under budget
    assert!(bounded.total_estimated_tokens <= 340, "expected compacted hierarchy tokens <= 340, got {}", bounded.total_estimated_tokens);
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
        make_edge(root_id, wt_a_id, EdgeKind::HardDependency), make_edge(root_id, wt_b_id, EdgeKind::HardDependency), make_edge(root_id, sl_empty_id, EdgeKind::HardDependency), make_edge(root_id, sl_overlap_id, EdgeKind::HardDependency),
        make_edge(root_id, done_id, EdgeKind::HardDependency), make_edge(root_id, cancelled_id, EdgeKind::HardDependency),
    ];

    let opts = CompileOptions { entry_task_ids: vec![root_id.to_string()], include_pinned_context: true };

    let plan = compile_workflow(&tasks, &edges, &[root_id.to_string()], &opts).unwrap();

    // Verify deterministic preview worktree_branch on GitWorktree tasks only
    for task in &plan.tasks {
        if task.isolation_mode == IsolationMode::GitWorktree {
            let expected = format!("lokiro/task/{}", &task.task_id[..8]);
            assert_eq!(task.worktree_branch.as_deref(), Some(expected.as_str()));
        } else { assert_eq!(task.worktree_branch, None); }
    }

    // Verify readable "Title (short_id)" labels in diagnostics without raw UUIDs
    let cancelled_diag = plan.diagnostics.iter().find(|d| d.code == "CANCELLED_DOWNSTREAM_SKIPPED").expect("CANCELLED_DOWNSTREAM_SKIPPED diagnostic");
    assert_eq!(cancelled_diag.task_ids, vec![cancelled_id]);
    assert!(cancelled_diag.message.contains("Cancelled Draft (77777777)"));
    assert!(cancelled_diag.message.contains("Release Rollup (11111111)"));
    assert!(!cancelled_diag.message.contains(cancelled_id));

    let done_diag = plan.diagnostics.iter().find(|d| d.code == "DONE_TASK_SATISFIED").expect("DONE_TASK_SATISFIED diagnostic");
    assert_eq!(done_diag.task_ids, vec![done_id]);
    assert!(done_diag.message.contains("Already Finished (66666666)"));
    assert!(!done_diag.message.contains(done_id));

    let empty_scope_diag = plan.diagnostics.iter().find(|d| d.code == "EMPTY_WRITE_SCOPE_WILDCARD").expect("EMPTY_WRITE_SCOPE_WILDCARD diagnostic");
    assert_eq!(empty_scope_diag.task_ids, vec![sl_empty_id]);
    assert!(empty_scope_diag.message.contains("Shared Lock Wildcard (44444444)"));
    assert!(!empty_scope_diag.message.contains(sl_empty_id));

    let wt_overlap_diag = plan.diagnostics.iter().find(|d| d.code == "WORKTREE_MERGE_OVERLAP").expect("WORKTREE_MERGE_OVERLAP diagnostic");
    assert_eq!(wt_overlap_diag.task_ids, vec![wt_a_id, wt_b_id]);
    assert!(wt_overlap_diag.message.contains("Worktree Alpha (22222222)"));
    assert!(wt_overlap_diag.message.contains("Worktree Beta (33333333)"));
    assert!(!wt_overlap_diag.message.contains(wt_a_id));
    assert!(!plan.diagnostics.iter().any(|d| d.code == "SERIAL_BARRIER_INSERTED"));

    // Hierarchy error diagnostics also format readable titles and keep full task_ids
    let hierarchy_diag = plan.diagnostics.iter().find(|d| d.code == "HIERARCHY_MAX_CHILDREN_EXCEEDED").expect("HIERARCHY_MAX_CHILDREN_EXCEEDED diagnostic");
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
}

#[test]
fn hierarchy_budget_does_not_invert_priority_against_scoped_docs_and_leases() {
    let mut task = make_task("leaf-prio", TaskStatus::Ready, IsolationMode::GitWorktree, &["crates/core/**"]);
    task.context_doc_ids = vec!["doc-scoped-big".to_string()];

    let docs = vec![
        MasterContextDoc {
            id: "doc-pinned-small".to_string(), workspace_id: "ws-1".to_string(), slug: "01-rules".to_string(), title: "Rules".to_string(),
            content: "Keep invariants.".to_string(), version: 1, pinned: true, tags: vec![], updated_by: "human".to_string(), created_at: ts(1), updated_at: ts(1),
        },
        MasterContextDoc {
            id: "doc-scoped-big".to_string(), workspace_id: "ws-1".to_string(), slug: "02-scoped".to_string(), title: "Big Scoped Guide".to_string(),
            content: "Scoped details paragraph.\n\n".repeat(40), version: 1, pinned: false, tags: vec!["core".to_string()], updated_by: "human".to_string(), created_at: ts(1), updated_at: ts(1),
        },
    ];

    let leases = vec![FileLease {
        id: "lease-low-prio".to_string(), workspace_id: "ws-1".to_string(), run_id: Some("run-1".to_string()), task_id: "other".to_string(), agent_id: "ag-other".to_string(),
        glob_pattern: "crates/other/src/very_long_module_name.rs".to_string(), exclusive: true, acquired_at: ts(1), expires_at: ts(600),
    }];

    // Base packet fills up to budget=200 using scoped_docs + leases.
    let base = build_context_packet(&task, Some("run-1"), &docs, vec![], leases.clone(), vec![], Some(200));
    assert!(base.section_tokens.scoped_docs > 100);

    // Attaching ancestor_chain must NOT be starved by lower-priority scoped_docs / leases!
    let ancestors = vec![AncestorContextSlice {
        task_id: "parent-goal".to_string(), title: "Parent Goal".to_string(),
        description: "High-priority parent specification that must survive scoped doc pressure.".to_string(),
        decomposition_summary: Some("Split into core and mcp leaf subtasks.".to_string()),
        shared_conversation_id: None,
    }];
    let enriched = base.with_hierarchy_budgeted(ancestors.clone(), vec![], None, Some("parent-goal".to_string()), Some(200));
    assert!(enriched.total_estimated_tokens <= 200);
    assert_eq!(enriched.ancestor_chain.len(), 1);
    assert!(enriched.ancestor_chain[0].description.contains("High-priority parent specification"));
    assert!(enriched.section_tokens.ancestor_chain > 20, "ancestor_chain must take priority over scoped_docs");
    assert!(enriched.truncated_sections.contains(&"scoped_docs".to_string()));

    // Single-pass build_context_packet_with_hierarchy also protects ancestors & handoffs against an oversized pinned doc.
    let huge_pinned = MasterContextDoc {
        id: "doc-pinned-giant".to_string(), workspace_id: "ws-1".to_string(), slug: "00-giant".to_string(), title: "Giant Pinned".to_string(),
        content: "# Architecture\n\nDetailed section body.\n\n".repeat(120), version: 1, pinned: true, tags: vec![], updated_by: "human".to_string(), created_at: ts(1), updated_at: ts(1),
    };
    let handoffs = vec![UpstreamHandoffSlice {
        task_id: "up-1".to_string(), task_title: "Upstream Step".to_string(), edge_kind: EdgeKind::ArtifactHandoff,
        diff_summary: Some("src/lib.rs (+12)".to_string()), handoff_summary: Some("Completed schema update.".to_string()),
    }];
    let unified = lokiro_core::context::build_context_packet_with_hierarchy(
        &task, Some("run-1"), &[huge_pinned], handoffs, leases, vec![], ancestors, vec![], None, Some("parent-goal".to_string()), Some(240),
    );
    assert!(unified.total_estimated_tokens <= 240);
    assert!(!unified.pinned_docs.is_empty());
    assert_eq!(unified.ancestor_chain.len(), 1, "oversized pinned doc must not starve ancestor_chain");
    assert_eq!(unified.upstream_handoffs.len(), 1, "oversized pinned doc must not starve upstream_handoffs");
    assert!(unified.truncated_sections.contains(&"pinned_docs".to_string()));
}

#[test]
fn cjk_hierarchy_compaction_obeys_utf8_byte_token_budget() {
    let task = make_task("leaf-cjk", TaskStatus::Ready, IsolationMode::GitWorktree, &["crates/core/**"]);
    let ancestors = vec![
        AncestorContextSlice {
            task_id: "root-cn".to_string(), title: "根目标".to_string(),
            description: "这是用于验证中文多字节文本预算裁剪精度的超长根任务描述。".repeat(40),
            decomposition_summary: Some("拆分为三个互不重叠的子任务并按底向上执行。".repeat(30)),
            shared_conversation_id: None,
        },
        AncestorContextSlice {
            task_id: "parent-cn".to_string(), title: "父任务".to_string(),
            description: "优化上下文切片预算优先级并防止中文字节膨胀触发二次截断。".repeat(40),
            decomposition_summary: Some("优先保留直接父任务说明以及关键交接摘要。".repeat(30)),
            shared_conversation_id: None,
        },
    ];
    let siblings = vec![SiblingTaskSlice {
        task_id: "sib-cn".to_string(), title: "兄弟任务".to_string(), status: TaskStatus::Done,
        write_scope: vec!["crates/mcp/**".to_string()],
        handoff_summary: Some("已完成增量上下文下发与资源列表上限控制。".repeat(30)),
    }];

    let budget = 260usize;
    let packet = lokiro_core::context::build_context_packet_with_hierarchy(
        &task, Some("run-cjk"), &[], vec![], vec![], vec![], ancestors, siblings, None, Some("parent-cn".to_string()), Some(budget),
    );
    assert!(packet.total_estimated_tokens <= budget, "CJK packet exceeded budget: {} > {budget}", packet.total_estimated_tokens);
    assert_eq!(packet.total_estimated_tokens, packet.section_tokens.total());
    // Both ancestors survive because UTF-8 byte compaction did not overshoot 3x!
    assert_eq!(packet.ancestor_chain.len(), 2, "both CJK ancestors should survive byte-accurate compaction");
    assert!(packet.truncated_sections.contains(&"ancestor_chain".to_string()));
}

#[test]
fn markdown_slicing_preserves_boundaries_and_reports_truncated_and_omitted_docs() {
    let md = "# Overview\n\nWAL persistence guarantees crash recovery across restarts.\n\n## Code Example\n```rust\nfn very_long_code_block() {\n    let a = 1;\n    let b = 2;\n    let c = 3;\n    let d = 4;\n    let e = 5;\n    let f = 6;\n    let g = 7;\n    let h = 8;\n}\n```\n\n## Footer\nTail notes.";
    let sliced = lokiro_core::context::slice_markdown_to_token_budget(md, 30);
    assert!(estimate_tokens(&sliced) <= 30, "sliced markdown exceeded budget: {}", estimate_tokens(&sliced));
    assert!(sliced.contains("WAL persistence guarantees crash recovery"));
    // Must not leave an unclosed triple-backtick code fence
    assert_eq!(sliced.matches("```").count() % 2, 0, "must not leave unclosed code fence:\n{sliced}");

    // Multiple high-relevance scoped docs: 2nd doc gets a summary slice when enough budget remains, 3rd omitted doc reported in omitted_doc_ids.
    let mut task = make_task("leaf-md", TaskStatus::Ready, IsolationMode::GitWorktree, &["crates/core/**"]);
    task.context_doc_ids = vec!["doc-s1".to_string(), "doc-s2".to_string(), "doc-s3".to_string()];
    let docs = vec![
        MasterContextDoc {
            id: "doc-s1".to_string(), workspace_id: "ws-1".to_string(), slug: "01-first".to_string(), title: "First Spec".to_string(),
            content: "# First\n\nCompact primary contract.".to_string(), version: 1, pinned: false, tags: vec![], updated_by: "human".to_string(), created_at: ts(1), updated_at: ts(1),
        },
        MasterContextDoc {
            id: "doc-s2".to_string(), workspace_id: "ws-1".to_string(), slug: "02-second".to_string(), title: "Second Spec".to_string(),
            content: "# Second\n\nKey paragraph for second scoped document.\n\n## Extra\n".to_string() + &"Long filler text here. ".repeat(80),
            version: 1, pinned: false, tags: vec![], updated_by: "human".to_string(), created_at: ts(1), updated_at: ts(1),
        },
        MasterContextDoc {
            id: "doc-s3".to_string(), workspace_id: "ws-1".to_string(), slug: "03-third".to_string(), title: "Third Spec".to_string(),
            content: "# Third\n\n".to_string() + &"Third document body content. ".repeat(80),
            version: 1, pinned: false, tags: vec![], updated_by: "human".to_string(), created_at: ts(1), updated_at: ts(1),
        },
    ];

    // Budget ~110 leaves ~90 tokens after task_core + doc-s1 -> enough to slice doc-s2 (>= 48 tok), not enough for doc-s3!
    let packet = build_context_packet(&task, Some("run-md"), &docs, vec![], vec![], vec![], Some(110));
    assert!(packet.total_estimated_tokens <= 110);
    assert_eq!(packet.scoped_docs.len(), 2, "second scoped doc should keep a summary slice instead of being dropped");
    assert_eq!(packet.scoped_docs[0].id, "doc-s1");
    assert_eq!(packet.scoped_docs[1].id, "doc-s2");
    assert!(packet.scoped_docs[1].content.contains("Key paragraph for second scoped document."));
    assert!(packet.truncated_sections.contains(&"scoped_docs".to_string()));
    assert_eq!(packet.omitted_doc_ids, vec!["doc-s3".to_string()]);
}

#[test]
fn score_doc_relevance_matches_untagged_docs_by_slug_and_markdown_headings() {
    let mut task = make_task("t-score", TaskStatus::Ready, IsolationMode::GitWorktree, &["crates/lokiro-mcp/src/tools.rs"]);
    task.title = "Optimize Context Slicing Pipeline".to_string();
    task.read_scope = vec!["crates/lokiro-core/src/context.rs".to_string()];

    let slug_matched = MasterContextDoc {
        id: "doc-slug".to_string(), workspace_id: "ws-1".to_string(), slug: "lokiro-mcp/tools-guide".to_string(), title: "Untagged MCP".to_string(),
        content: "Plain prose without headings.".to_string(), version: 1, pinned: false, tags: vec![], updated_by: "human".to_string(), created_at: ts(1), updated_at: ts(1),
    };
    let heading_matched = MasterContextDoc {
        id: "doc-heading".to_string(), workspace_id: "ws-1".to_string(), slug: "general-notes".to_string(), title: "General Notes".to_string(),
        content: "# Workspace Guide\n\n## Slicing Strategy\nDetails about slicing.".to_string(), version: 1, pinned: false, tags: vec![], updated_by: "human".to_string(), created_at: ts(1), updated_at: ts(1),
    };
    let unrelated = MasterContextDoc {
        id: "doc-unrelated".to_string(), workspace_id: "ws-1".to_string(), slug: "marketing-faq".to_string(), title: "Marketing".to_string(),
        content: "# Brand Colors\n\n## Typography\nUse clean fonts.".to_string(), version: 1, pinned: false, tags: vec![], updated_by: "human".to_string(), created_at: ts(1), updated_at: ts(1),
    };

    assert_eq!(score_doc_relevance(&slug_matched, &task), 25);
    assert_eq!(score_doc_relevance(&heading_matched, &task), 15);
    assert_eq!(score_doc_relevance(&unrelated, &task), 0);
}

#[test]
fn subagent_assist_policy_defaults_enabled_clamps_bounds_and_is_volatile_for_relevance() {
    use lokiro_core::{
        DEFAULT_SUBAGENT_MAX_PARALLEL, MAX_SUBAGENT_MAX_PARALLEL, MIN_SUBAGENT_MAX_PARALLEL,
        SubagentAssistPolicy,
    };

    // Default enabled for empty/null/legacy metadata
    let default_null = SubagentAssistPolicy::from_task_metadata(&serde_json::Value::Null);
    let default_empty = SubagentAssistPolicy::from_task_metadata(&serde_json::json!({}));
    assert_eq!(default_null, SubagentAssistPolicy::default());
    assert_eq!(default_empty, SubagentAssistPolicy::default());
    assert!(default_empty.enabled);
    assert_eq!(default_empty.max_parallel_subagents, DEFAULT_SUBAGENT_MAX_PARALLEL);
    assert!(default_empty.allow_write_delegation);
    assert_eq!(default_empty.preferred_model, None);

    // Explicit disable via top-level boolean and string
    let disabled_bool = SubagentAssistPolicy::from_task_metadata(&serde_json::json!({
        "subagent_assist": false
    }));
    assert!(!disabled_bool.enabled);
    let disabled_str = SubagentAssistPolicy::from_task_metadata(&serde_json::json!({
        "subagent_assist": "off"
    }));
    assert!(!disabled_str.enabled);

    // Clamping lower and upper bounds
    let clamped_low = SubagentAssistPolicy::from_task_metadata(&serde_json::json!({
        "subagent_max_parallel": 0
    }));
    assert_eq!(clamped_low.max_parallel_subagents, MIN_SUBAGENT_MAX_PARALLEL);
    let clamped_neg = SubagentAssistPolicy::from_task_metadata(&serde_json::json!({
        "subagent_max_parallel": -5
    }));
    assert_eq!(clamped_neg.max_parallel_subagents, MIN_SUBAGENT_MAX_PARALLEL);
    let clamped_high = SubagentAssistPolicy::from_task_metadata(&serde_json::json!({
        "subagent_max_parallel": 64
    }));
    assert_eq!(clamped_high.max_parallel_subagents, MAX_SUBAGENT_MAX_PARALLEL);

    // Nested `subagent_policy` with top-level flat override precedence
    let merged = SubagentAssistPolicy::from_task_metadata(&serde_json::json!({
        "subagent_policy": {
            "enabled": false,
            "max_parallel_subagents": 2,
            "allow_write_delegation": false,
            "preferred_model": "flash"
        },
        "subagent_assist": true,
        "subagent_max_parallel": 6,
        "subagent_model": "  pro  "
    }));
    assert!(merged.enabled);
    assert_eq!(merged.max_parallel_subagents, 6);
    assert!(!merged.allow_write_delegation);
    assert_eq!(merged.preferred_model.as_deref(), Some("pro"));

    // Volatile metadata keys must NOT pollute context doc relevance scoring or prefix stability
    let task_a = make_task("t-sub-a", TaskStatus::Ready, IsolationMode::GitWorktree, &["crates/core/**"]);
    let mut task_b = task_a.clone();
    task_b.metadata = serde_json::json!({
        "subagent_assist": true,
        "subagent_max_parallel": 6,
        "subagent_allow_write": true,
        "subagent_model": "billing",
        "subagent_policy": { "enabled": true, "preferred_model": "billing" }
    });
    let billing_doc = MasterContextDoc {
        id: "doc-billing".to_string(),
        workspace_id: "ws-1".to_string(),
        slug: "billing".to_string(),
        title: "Billing Rules".to_string(),
        content: "Billing subsystem".to_string(),
        version: 1,
        pinned: false,
        tags: vec!["billing".to_string()],
        updated_by: "human".to_string(),
        created_at: ts(1),
        updated_at: ts(1),
    };
    assert_eq!(score_doc_relevance(&billing_doc, &task_a), 0);
    assert_eq!(score_doc_relevance(&billing_doc, &task_b), 0);
}

#[test]
fn compiler_orders_tasks_deterministically_by_p0_p1_p2_p3_priority_tiers() {
    use lokiro_core::PriorityLevel;

    // Create 4 leaf tasks under two parents (each parent <= 3 children):
    // Deliberately create lower-priority tasks EARLIER so priority MUST override created_at.
    let mut root = make_task("root", TaskStatus::Backlog, IsolationMode::SharedLock, &["crates/root/**"]);
    root.apply_priority_level(PriorityLevel::P2);
    root.created_at = ts(1);

    let mut branch_low = make_task("branch-low", TaskStatus::Backlog, IsolationMode::SharedLock, &["crates/bl/**"]);
    branch_low.apply_priority_level(PriorityLevel::P3);
    branch_low.created_at = ts(2);

    let mut branch_high = make_task("branch-high", TaskStatus::Backlog, IsolationMode::SharedLock, &["crates/bh/**"]);
    branch_high.apply_priority_level(PriorityLevel::P0);
    branch_high.created_at = ts(3);

    let mut leaf_p3 = make_task("leaf-p3", TaskStatus::Ready, IsolationMode::GitWorktree, &["crates/l3/**"]);
    leaf_p3.apply_priority_level(PriorityLevel::P3);
    leaf_p3.created_at = ts(10);

    let mut leaf_p2 = make_task("leaf-p2", TaskStatus::Ready, IsolationMode::GitWorktree, &["crates/l2/**"]);
    leaf_p2.apply_priority_level(PriorityLevel::P2);
    leaf_p2.created_at = ts(20);

    let mut leaf_p1 = make_task("leaf-p1", TaskStatus::Ready, IsolationMode::GitWorktree, &["crates/l1/**"]);
    leaf_p1.apply_priority_level(PriorityLevel::P1);
    leaf_p1.created_at = ts(30);

    let mut leaf_p0 = make_task("leaf-p0", TaskStatus::Ready, IsolationMode::GitWorktree, &["crates/l0/**"]);
    leaf_p0.apply_priority_level(PriorityLevel::P0);
    leaf_p0.created_at = ts(40);

    // Extra P0 leaf with lower fine-grained numeric priority (92 < 100) created earlier than leaf-p0:
    // weight 100 must still sort ahead of weight 92.
    let mut leaf_p0_fine = make_task("leaf-p0-fine", TaskStatus::Ready, IsolationMode::GitWorktree, &["crates/l0f/**"]);
    leaf_p0_fine.priority = 92;
    leaf_p0_fine.created_at = ts(5);

    let tasks = vec![
        leaf_p3.clone(),
        leaf_p2.clone(),
        branch_low.clone(),
        root.clone(),
        leaf_p1.clone(),
        branch_high.clone(),
        leaf_p0_fine.clone(),
        leaf_p0.clone(),
    ];
    let edges = vec![
        make_edge("root", "branch-low", EdgeKind::HardDependency),
        make_edge("root", "branch-high", EdgeKind::HardDependency),
        make_edge("branch-low", "leaf-p3", EdgeKind::HardDependency),
        make_edge("branch-low", "leaf-p2", EdgeKind::HardDependency),
        make_edge("branch-high", "leaf-p1", EdgeKind::HardDependency),
        make_edge("branch-high", "leaf-p0", EdgeKind::HardDependency),
        make_edge("branch-high", "leaf-p0-fine", EdgeKind::HardDependency),
    ];

    let opts = CompileOptions { entry_task_ids: vec!["root".to_string()], include_pinned_context: false };
    let plan1 = compile_workflow_with_docs(&tasks, &edges, &[], &["root".to_string()], &opts).unwrap();
    assert!(!plan1.has_errors);

    let ordered_ids: Vec<&str> = plan1.tasks.iter().map(|t| t.task_id.as_str()).collect();
    assert_eq!(
        ordered_ids,
        vec![
            // Depth 0 leaves ordered strictly P0(100) > P0(92) > P1(70) > P2(40) > P3(10)
            "leaf-p0",
            "leaf-p0-fine",
            "leaf-p1",
            "leaf-p2",
            "leaf-p3",
            // Depth 1 branches ordered P0 > P3
            "branch-high",
            "branch-low",
            // Depth 2 root
            "root",
        ]
    );

    // Input order permutation must produce the exact same task order and plan_hash.
    let mut rev_tasks = tasks;
    rev_tasks.reverse();
    let mut rev_edges = edges;
    rev_edges.reverse();
    let plan2 = compile_workflow_with_docs(&rev_tasks, &rev_edges, &[], &["root".to_string()], &opts).unwrap();
    assert_eq!(plan1.tasks, plan2.tasks);
    assert_eq!(plan1.plan_hash, plan2.plan_hash);
}
