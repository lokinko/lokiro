//! Regression tests for orchestrator static/dynamic prefix separation,
//! Workspace Architecture & Hot-File Map caching, short cache keys,
//! prompt-echo sanitization, bounded session compaction, and transcript cache-drop annotations.

use std::path::PathBuf;

use chrono::{Duration as ChronoDuration, Utc};
use serde_json::json;
use uuid::Uuid;

use lokiro_core::{
    ApprovalPolicy, DiscoveryPolicy, EdgeKind, IsolationMode, MasterContextDoc, TaskAuthorType,
    TaskEdge, TaskNode, TaskStatus, estimate_tokens,
};
use lokiro_runtime::ConversationTurn;
use lokiro_server::orchestrator::{
    WORKSPACE_ARCH_MAP_MAX_TOKENS, build_cacheable_context_prefix,
    build_or_get_workspace_arch_map, compact_shared_session_turns, derive_prefix_cache_key,
    sanitize_context_summary, sanitize_decomposition_summary,
};
use lokiro_server::telemetry_sync::{ConversationBinding, parse_conversation_transcript};

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn sample_task(id: &str, ws_id: &str, title: &str, parent_id: Option<&str>) -> TaskNode {
    let now = Utc::now();
    TaskNode {
        id: id.to_string(),
        workspace_id: ws_id.to_string(),
        title: title.to_string(),
        description: format!("Description for {title}"),
        status: TaskStatus::Ready,
        priority: 10,
        isolation_mode: IsolationMode::GitWorktree,
        approval_policy: ApprovalPolicy::OnComplete,
        discovery_policy: DiscoveryPolicy::default(),
        write_scope: vec![format!("crates/{id}/**")],
        read_scope: vec![],
        context_doc_ids: vec![],
        assigned_agent_id: None,
        preferred_provider: None,
        created_by_type: TaskAuthorType::Agent,
        created_by_id: "planner".to_string(),
        parent_task_id: parent_id.map(ToString::to_string),
        kanban_column: "ready".to_string(),
        position_x: 0.0,
        position_y: 0.0,
        version: 1,
        metadata: json!({}),
        created_at: now,
        updated_at: now,
    }
}

#[test]
fn static_system_prefix_is_byte_identical_across_sibling_status_handoff_and_scoped_doc_changes() {
    let ws_id = "44b13fa6-6df1-46a7-8768-0955d21c8f7d";
    let tmp = TempDirGuard::new("lokiro-prefix-test");
    let crate_src = tmp.path.join("crates/demo-core/src");
    std::fs::create_dir_all(&crate_src).unwrap();
    std::fs::write(
        crate_src.join("lib.rs"),
        "//! Demo core domain crate.\npub fn hello() {}\n",
    )
    .unwrap();

    let mut parent = sample_task("parent-1", ws_id, "Optimize KV-Cache", None);
    parent.created_by_type = TaskAuthorType::Human;
    parent.metadata = json!({
        "decomposition_summary": "Split into core, runtime, and server modules."
    });

    let mut sib_a = sample_task("sib-a", ws_id, "Core Context", Some("parent-1"));
    sib_a.status = TaskStatus::Ready;
    let mut sib_b = sample_task("sib-b", ws_id, "Runtime Adapters", Some("parent-1"));
    sib_b.status = TaskStatus::Ready;

    let edges = vec![
        TaskEdge {
            id: "e1".to_string(),
            workspace_id: ws_id.to_string(),
            from_task_id: "parent-1".to_string(),
            to_task_id: "sib-a".to_string(),
            kind: EdgeKind::HardDependency,
            condition: None,
            created_at: Utc::now(),
        },
        TaskEdge {
            id: "e2".to_string(),
            workspace_id: ws_id.to_string(),
            from_task_id: "parent-1".to_string(),
            to_task_id: "sib-b".to_string(),
            kind: EdgeKind::HardDependency,
            condition: None,
            created_at: Utc::now(),
        },
    ];

    let now = Utc::now();
    let pinned = MasterContextDoc {
        id: "doc-pin".to_string(),
        workspace_id: ws_id.to_string(),
        slug: "invariants".to_string(),
        title: "Invariants".to_string(),
        content: "Keep WAL atomic.".to_string(),
        version: 1,
        pinned: true,
        tags: vec![],
        updated_by: "human".to_string(),
        created_at: now,
        updated_at: now,
    };
    let scoped = MasterContextDoc {
        id: "doc-scoped".to_string(),
        workspace_id: ws_id.to_string(),
        slug: "sib-a-only".to_string(),
        title: "Sib A Specific Guide".to_string(),
        content: "VOLATILE_SCOPED_DOC_CONTENT".to_string(),
        version: 1,
        pinned: false,
        tags: vec!["sib-a".to_string()],
        updated_by: "human".to_string(),
        created_at: now,
        updated_at: now,
    };
    sib_a.context_doc_ids = vec!["doc-scoped".to_string()];

    let tasks_wave_start = vec![parent.clone(), sib_a.clone(), sib_b.clone()];
    let prefix_1 = build_cacheable_context_prefix(
        ws_id,
        7420,
        Some(&tmp.path),
        &[pinned.clone(), scoped.clone()],
        &sib_a,
        &tasks_wave_start,
        &edges,
    );

    // Mutate sibling statuses, add volatile handoff info, and evaluate for sibling B
    sib_a.status = TaskStatus::Done;
    sib_b.status = TaskStatus::Running;
    let tasks_wave_mid = vec![parent, sib_a, sib_b.clone()];
    let prefix_2 = build_cacheable_context_prefix(
        ws_id,
        7420,
        Some(&tmp.path),
        &[pinned, scoped],
        &sib_b,
        &tasks_wave_mid,
        &edges,
    );

    assert_eq!(
        prefix_1, prefix_2,
        "system_prefix must stay 100% byte-identical across sibling status/scoped-doc changes"
    );
    assert!(
        !prefix_1.contains("Shared Sibling Plan"),
        "volatile Shared Sibling Plan must not appear in static system_prefix"
    );
    assert!(
        !prefix_1.contains("VOLATILE_SCOPED_DOC_CONTENT"),
        "task-specific scoped_docs must not appear in static system_prefix"
    );
    assert!(
        prefix_1.contains("Workspace Architecture & Hot-File Map"),
        "auto-cached architecture map must be injected when no pinned architecture doc exists"
    );
    assert!(prefix_1.contains("crates/demo-core"));
    assert!(prefix_1.contains("task_submit_handoff"));

    // Short deterministic prefix cache_key <= 64 chars
    let key_1 = derive_prefix_cache_key(ws_id, &prefix_1);
    let key_2 = derive_prefix_cache_key(ws_id, &prefix_2);
    assert_eq!(key_1, key_2);
    assert!(key_1.len() <= 64, "cache_key exceeded 64 chars: {key_1}");
    assert!(key_1.starts_with("lokiro:44b13fa6:"));

    // Auto-cached architecture map stays bounded within token ceiling
    let arch_map = build_or_get_workspace_arch_map(&tmp.path);
    assert!(estimate_tokens(&arch_map) <= WORKSPACE_ARCH_MAP_MAX_TOKENS);
}

#[test]
fn echoed_decomposition_summary_is_sanitized_in_finalize_and_prefix_render() {
    let ws_id = "44b13fa6-6df1-46a7-8768-0955d21c8f7d";
    let echoed = "Lokiro Workspace `44b13fa6-6df1-46a7-8768-0955d21c8f7d` | MCP Server URL: `http://127.0.0.1:7420/mcp`\n\
                  Workflow Execution Order: Unified Bottom-Up\n\n\
                  ## Master Context\n\
                  (No pinned context docs)\n\n\
                  ## Inherited Ancestor & Parent Context\n\
                  - Inherited Parent Understanding: Lokiro Workspace `44b13fa6`";

    assert_eq!(sanitize_context_summary(echoed, 256), "");

    let child1 = sample_task("c1", ws_id, "Core Layer", Some("p1"));
    let child2 = sample_task("c2", ws_id, "Runtime Layer", Some("p1"));
    let sanitized =
        sanitize_decomposition_summary(echoed, "Optimize Context", &[child1.clone(), child2]);
    assert!(!sanitized.contains("Lokiro Workspace "));
    assert!(sanitized.contains("Core Layer"));
    assert!(sanitized.contains("Runtime Layer"));

    // Even if historical DB metadata already holds a polluted summary, build_cacheable_context_prefix filters it out
    let mut polluted_parent = sample_task("p1", ws_id, "Optimize Context", None);
    polluted_parent.metadata = json!({ "decomposition_summary": echoed });
    let prefix = build_cacheable_context_prefix(
        ws_id,
        7420,
        None,
        &[],
        &child1,
        &[polluted_parent, child1.clone()],
        &[],
    );
    assert!(
        !prefix.contains("Inherited Parent Understanding: Lokiro Workspace"),
        "polluted echo summary leaked into prefix:\n{prefix}"
    );
}

#[test]
fn shared_conversation_session_turns_trigger_bounded_compaction() {
    let turns: Vec<ConversationTurn> = (0..14)
        .map(|i| ConversationTurn {
            role: if i % 2 == 0 { "user" } else { "assistant" }.to_string(),
            text: format!("Turn {i}: {}", "payload ".repeat(200)),
        })
        .collect();

    let compacted = compact_shared_session_turns(&turns, 4, 600);
    assert!(compacted.len() <= 5, "expected summary + <=4 recent turns, got {}", compacted.len());
    assert!(
        compacted[0].text.contains("[Compacted 10 earlier session turn(s)]"),
        "expected compacted digest turn: {:?}",
        compacted[0]
    );
    let total_tokens: usize = compacted.iter().map(|t| estimate_tokens(&t.text)).sum();
    assert!(
        total_tokens <= 600,
        "compacted turns exceeded max token ceiling: {total_tokens} > 600"
    );
    assert!(compacted.last().unwrap().text.starts_with("Turn 13:"));
}

#[tokio::test]
async fn telemetry_sync_annotates_model_switch_idle_gap_and_prefix_invalidation_drops() {
    let tmp = TempDirGuard::new("lokiro-tsync-diag");
    let transcript_path = tmp.path.join("transcript.jsonl");
    let t0 = Utc::now() - ChronoDuration::minutes(20);

    let lines = [
        // Step 1: cold start
        json!({
            "step_index": 1,
            "type": "PLANNER_RESPONSE",
            "created_at": t0.to_rfc3339(),
            "model": "gemini-4-neon-high",
            "input_tokens": 20000,
            "cache_read_tokens": 0,
            "output_tokens": 500
        })
        .to_string(),
        // Step 2 (+15s, same model, warm cache hit -> NO drop)
        json!({
            "step_index": 2,
            "type": "PLANNER_RESPONSE",
            "created_at": (t0 + ChronoDuration::seconds(15)).to_rfc3339(),
            "model": "gemini-4-neon-high",
            "input_tokens": 2000,
            "cache_read_tokens": 20000,
            "output_tokens": 400
        })
        .to_string(),
        // Step 3 (+30s, model switch -> cache drop: model_switch)
        json!({
            "step_index": 3,
            "type": "PLANNER_RESPONSE",
            "created_at": (t0 + ChronoDuration::seconds(30)).to_rfc3339(),
            "model": "gemini-4-hydrogen-high",
            "input_tokens": 24000,
            "cache_read_tokens": 0,
            "output_tokens": 400
        })
        .to_string(),
        // Step 4 (+330s -> gap 300s > 240s, same model -> cache drop: idle_ttl_gap)
        json!({
            "step_index": 4,
            "type": "PLANNER_RESPONSE",
            "created_at": (t0 + ChronoDuration::seconds(330)).to_rfc3339(),
            "model": "gemini-4-hydrogen-high",
            "input_tokens": 26000,
            "cache_read_tokens": 0,
            "output_tokens": 400
        })
        .to_string(),
        // Step 5 (+345s -> gap 15s <= 240s, same model -> cache drop: prefix_invalidation)
        json!({
            "step_index": 5,
            "type": "PLANNER_RESPONSE",
            "created_at": (t0 + ChronoDuration::seconds(345)).to_rfc3339(),
            "model": "gemini-4-hydrogen-high",
            "input_tokens": 25000,
            "cache_read_tokens": 2000,
            "output_tokens": 400
        })
        .to_string(),
    ]
    .join("\n");
    std::fs::write(&transcript_path, lines).unwrap();

    let binding = ConversationBinding {
        workspace_id: "ws-1".to_string(),
        primary_task_id: Some("task-1".to_string()),
        candidate_task_ids: vec!["task-1".to_string()],
        run_id: Some("run-1".to_string()),
        agent_id: Some("agent-1".to_string()),
        phase: "executing".to_string(),
        fallback_model: Some("gemini-4-neon-high".to_string()),
    };

    let records = parse_conversation_transcript(&transcript_path, "conv-diag", &binding).await;
    assert_eq!(records.len(), 5);

    // Step 1: cold start, no prior turn
    assert_eq!(records[0].metadata["model_switched"], false);
    assert!(records[0].metadata.get("prev_turn_gap_sec").is_none());
    assert!(records[0].metadata.get("cache_drop_reason").is_none());

    // Step 2: warm hit
    assert_eq!(records[1].metadata["prev_turn_gap_sec"], 15);
    assert_eq!(records[1].metadata["model_switched"], false);
    assert!(records[1].metadata.get("cache_drop_reason").is_none());

    // Step 3: model_switch
    assert_eq!(records[2].metadata["prev_turn_gap_sec"], 15);
    assert_eq!(records[2].metadata["model_switched"], true);
    assert_eq!(records[2].metadata["cache_drop_reason"], "model_switch");

    // Step 4: idle_ttl_gap (>240s)
    assert_eq!(records[3].metadata["prev_turn_gap_sec"], 300);
    assert_eq!(records[3].metadata["model_switched"], false);
    assert_eq!(records[3].metadata["cache_drop_reason"], "idle_ttl_gap");

    // Step 5: prefix_invalidation (same model, gap <= 240s)
    assert_eq!(records[4].metadata["prev_turn_gap_sec"], 15);
    assert_eq!(records[4].metadata["model_switched"], false);
    assert_eq!(
        records[4].metadata["cache_drop_reason"],
        "prefix_invalidation"
    );
}
