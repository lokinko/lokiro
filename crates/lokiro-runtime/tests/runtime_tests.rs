use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use chrono::{Duration as ChronoDuration, Utc};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::mpsc;
use uuid::Uuid;

use lokiro_core::{ AgentProvider, AgentTransport, ApprovalKind, ApprovalPolicy, DiscoveryPolicy, FileLease, IsolationMode, LokiroError, LokiroResult, ReasoningEffort, TaskNode, TaskStatus };
use lokiro_runtime::{
    ANTIGRAVITY_MODEL_PRESETS, ANTIGRAVITY_SUPPORTED_EFFORTS, AdapterEvent, AntigravityCliAdapter, AntigravityConnector, AntigravityConversationAdapter, AntigravityModelCatalog, AntigravityModelTier, ApprovalBridge,
    ApprovalDecision, BoxFuture, CliProjectEnvAction, CodexApiAdapter, CodexAppServerAdapter, CodexExecAdapter, ConversationTurn, DEFAULT_ANTIGRAVITY_EFFORT, DEFAULT_ANTIGRAVITY_MODEL,
    DEFAULT_ANTIGRAVITY_MODELS_CACHE_TTL, ExecutionContext, GeminiApiAdapter, JsonRpcFrame, LeaseAcquireRequest, LeaseEvaluator, LeaseManager, LocalProjectDiscoveryPaths, MAX_CODEX_API_CONCURRENCY, MAX_PROMPT_CACHE_KEY_LEN, MockAgentAdapter,
    MockAgentConfig, MockFileWrite, MockRuntimeCallbacks, RuntimeAdapter, SessionContinuation, WorktreeManager, WorktreeResumeState, antigravity_default_effort_for_model, antigravity_models_cache_ttl, antigravity_preset_model_ids, antigravity_project_path_matches, antigravity_tier_for_effort,
    build_resolved_command, compact_gemini_conversation_history, compute_antigravity_models_fingerprint, detect_local_runtimes, discover_antigravity_models, find_antigravity_model_preset, format_codex_approval_response, format_codex_approval_response_for_request, infer_antigravity_tier_hint, invalidate_antigravity_models_cache,
    normalize_antigravity_project_path, normalize_prompt_cache_key, parse_agy_cli_models_output, parse_antigravity_models_response, parse_codex_account_response, parse_codex_approval_request, parse_codex_login_status, parse_codex_model_list_response, parse_codex_notification, parse_jsonrpc_frame,
    resolve_binary_path, resolve_git_binary,
};

struct TempDirGuard { path: PathBuf }

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDirGuard { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.path); } }

fn sample_task(id: &str, write_scope: Vec<&str>, isolation_mode: IsolationMode) -> TaskNode {
    let now = Utc::now();
    TaskNode {
        id: id.to_string(), workspace_id: "ws-1".to_string(), title: format!("Task {id}"), description: "Implement runtime unit".to_string(), status: TaskStatus::Ready,
        priority: 10, isolation_mode, approval_policy: ApprovalPolicy::None, discovery_policy: DiscoveryPolicy::default(),
        write_scope: write_scope.into_iter().map(str::to_string).collect(), read_scope: vec![], context_doc_ids: vec![], assigned_agent_id: None, preferred_provider: None,
        created_by_type: lokiro_core::TaskAuthorType::Human, created_by_id: "human_director".to_string(), parent_task_id: None, kanban_column: "ready".to_string(),
        position_x: 0.0, position_y: 0.0, version: 1, metadata: json!({}), created_at: now, updated_at: now,
    }
}

fn sample_ctx(working_dir: PathBuf, task: TaskNode) -> ExecutionContext {
    ExecutionContext {
        workspace_id: task.workspace_id.clone(), run_id: Some("run-12345678".to_string()), step_id: "step-1".to_string(), agent_id: "agent-1".to_string(), task,
        workspace_root: working_dir.clone(), working_dir, mcp_server_url: Some("http://127.0.0.1:8787/mcp".to_string()), prompt: "Build and verify module".to_string(),
        system_prompt: None, session_continuation: None, cache_key: None, conversation_history: Vec::new(), model: Some("gpt-4.1".to_string()), effort: Some(lokiro_core::ReasoningEffort::High), approval_handler: None, metadata: json!({}),
    }
}

#[test]
fn glob_and_prefix_overlap_matrix() {
    // True overlaps
    assert!(LeaseEvaluator::patterns_overlap("crates/lokiro-core/**", "crates/lokiro-core/src/compiler.rs").unwrap());
    assert!(LeaseEvaluator::patterns_overlap("src/**", "src/api/*").unwrap());
    assert!(LeaseEvaluator::patterns_overlap("./src\\api\\*", "src/**\\routes.rs").unwrap());
    assert!(LeaseEvaluator::patterns_overlap("src/{api,web}/*", "src/web/index.ts").unwrap());
    assert!(LeaseEvaluator::patterns_overlap("**/*", "crates/lokiro-runtime/src/lib.rs").unwrap());
    assert!(LeaseEvaluator::patterns_overlap("*.rs", "src/main.rs").unwrap());
    assert!(LeaseEvaluator::patterns_overlap("src/a/", "src/a/file.rs").unwrap());

    // Disjoint patterns
    assert!(!LeaseEvaluator::patterns_overlap("crates/lokiro-core/**", "crates/lokiro-runtime/**").unwrap());
    assert!(!LeaseEvaluator::patterns_overlap("src/*.rs", "src/*.ts").unwrap());
    assert!(!LeaseEvaluator::patterns_overlap("src/a.rs", "src/b.rs").unwrap());
    assert!(!LeaseEvaluator::patterns_overlap("docs/**", "web/**").unwrap());

    // Scope containment
    assert!(LeaseEvaluator::is_pattern_covered("crates/lokiro-core/src/model.rs", &["crates/lokiro-core/**".into()]).unwrap());
    assert!(LeaseEvaluator::is_pattern_covered("src/api/*", &["src/**".into()]).unwrap());
    assert!(!LeaseEvaluator::is_pattern_covered("src/**", &["src/api/*".into()]).unwrap());

    // Policy violations on unsafe patterns
    assert!(matches!(LeaseEvaluator::normalize_glob("../etc/passwd"), Err(LokiroError::PolicyViolation(_))));
    assert!(matches!(LeaseEvaluator::normalize_glob("/etc/passwd"), Err(LokiroError::PolicyViolation(_))));
    assert!(matches!(LeaseEvaluator::normalize_glob(r"C:\Windows\System32"), Err(LokiroError::PolicyViolation(_))));
}

#[test]
fn lease_manager_conflicts_and_ttl_expiration() {
    let mgr = LeaseManager::new();
    let t0 = Utc::now();

    let l1 = mgr.acquire(
            LeaseAcquireRequest { workspace_id: "ws-1".into(), run_id: Some("run-1".into()), task_id: "task-1".into(), agent_id: "agent-1".into(), glob_pattern: "crates/lokiro-core/**".into(), exclusive: true, ttl_seconds: Some(30) }, t0,
        ).expect("initial lease should succeed");

    // Conflicting exclusive lease from another task is denied
    let conflict = mgr.acquire(
        LeaseAcquireRequest { workspace_id: "ws-1".into(), run_id: Some("run-1".into()), task_id: "task-2".into(), agent_id: "agent-2".into(), glob_pattern: "crates/lokiro-core/src/compiler.rs".into(), exclusive: true, ttl_seconds: Some(30) },
        t0 + ChronoDuration::seconds(5),
    );
    assert!(matches!(conflict, Err(LokiroError::LeaseDenied(_))));

    // Idempotent renewal by same (task_id, agent_id, glob)
    let renewed = mgr.acquire(
            LeaseAcquireRequest { workspace_id: "ws-1".into(), run_id: Some("run-1".into()), task_id: "task-1".into(), agent_id: "agent-1".into(), glob_pattern: "./crates\\lokiro-core/**".into(), exclusive: true, ttl_seconds: Some(60) },
            t0 + ChronoDuration::seconds(10),
        ).expect("renewal should succeed");
    assert_eq!(renewed.id, l1.id);
    assert_eq!(renewed.expires_at, t0 + ChronoDuration::seconds(70));

    // After TTL expiration, sweep frees it and task-2 can acquire
    let after_ttl = t0 + ChronoDuration::seconds(71);
    let swept = mgr.sweep_expired(after_ttl).expect("sweep");
    assert_eq!(swept.len(), 1);
    assert_eq!(swept[0].id, l1.id);

    let l2 = mgr.acquire(
            LeaseAcquireRequest { workspace_id: "ws-1".into(), run_id: Some("run-1".into()), task_id: "task-2".into(), agent_id: "agent-2".into(), glob_pattern: "crates/lokiro-core/src/compiler.rs".into(), exclusive: true, ttl_seconds: Some(30) },
            after_ttl,
        ).expect("task-2 acquires after expiration");
    assert_eq!(l2.task_id, "task-2");

    // Shared read leases coexist on overlapping patterns
    let read_a = FileLease {
        id: "r-a".into(), workspace_id: "ws-1".into(), run_id: None, task_id: "t-a".into(), agent_id: "ag-a".into(), glob_pattern: "src/**".into(), exclusive: false, acquired_at: after_ttl, expires_at: after_ttl + ChronoDuration::seconds(60),
    };
    let shared_leases = [read_a];
    let read_conflicts = LeaseEvaluator::find_conflicts("ws-1", "t-b", "ag-b", "src/api/*", false, &shared_leases, after_ttl).unwrap();
    assert!(read_conflicts.is_empty());
}

#[test]
fn lease_manager_track_release_and_race_free_reconcile() {
    let mgr = LeaseManager::new();
    let t0 = Utc::now();

    let l1 = FileLease {
        id: "sqlite-lease-1".into(), workspace_id: "ws-sync".into(), run_id: Some("run-1".into()), task_id: "task-1".into(), agent_id: "ag-1".into(),
        glob_pattern: "src/a.rs".into(), exclusive: true, acquired_at: t0, expires_at: t0 + ChronoDuration::seconds(120),
    };
    let l2 = FileLease {
        id: "sqlite-lease-2".into(), workspace_id: "ws-sync".into(), run_id: Some("run-1".into()), task_id: "task-2".into(), agent_id: "ag-2".into(),
        glob_pattern: "src/b.rs".into(), exclusive: true, acquired_at: t0, expires_at: t0 + ChronoDuration::seconds(120),
    };
    mgr.track(l1.clone()).unwrap();
    mgr.track(l2.clone()).unwrap();

    // Capture snapshot_seq BEFORE a concurrent acquisition of l3.
    let snap_seq = mgr.current_seq();

    // Concurrent acquisition happens after snapshot_seq while l1 was deleted in SQLite.
    let l3 = FileLease {
        id: "sqlite-lease-3".into(), workspace_id: "ws-sync".into(), run_id: None, task_id: "task-3".into(), agent_id: "ag-3".into(), glob_pattern: "src/c.rs".into(), exclusive: true, acquired_at: t0, expires_at: t0 + ChronoDuration::seconds(120),
    };
    mgr.track(l3.clone()).unwrap();

    // Reconcile with SQLite snapshot containing only l2 (l1 was released; l3 wasn't in snapshot yet).
    mgr.reconcile_workspace("ws-sync", vec![l2.clone()], snap_seq).unwrap();

    let active = mgr.active_leases("ws-sync", t0).unwrap();
    let active_ids: Vec<&str> = active.iter().map(|l| l.id.as_str()).collect();
    assert!(!active_ids.contains(&"sqlite-lease-1"), "stale l1 must be removed");
    assert!(active_ids.contains(&"sqlite-lease-2"), "active l2 must be kept");
    assert!(active_ids.contains(&"sqlite-lease-3"), "concurrent l3 must be preserved");

    // Targeted release_for_run and release_for_task remove matching entries.
    assert_eq!(mgr.release_for_run("run-1").unwrap().len(), 1);
    assert_eq!(mgr.release_for_task("task-3").unwrap().len(), 1);
    assert!(mgr.active_leases("ws-sync", t0).unwrap().is_empty());

    // Stale reconcile_workspace snapshot captured BEFORE a concurrent release_by_id / release_for_task
    // must NEVER resurrect the already-released lease back into memory!
    mgr.track(l1.clone()).unwrap();
    mgr.track(l2.clone()).unwrap();
    let stale_snap_seq = mgr.current_seq();
    assert!(mgr.release_by_id(&l1.id).unwrap().is_some());
    assert_eq!(mgr.release_for_task(&l2.task_id).unwrap().len(), 1);

    // Reconcile arrives late with the pre-release SQLite snapshot containing both l1 and l2.
    mgr.reconcile_workspace("ws-sync", vec![l1.clone(), l2.clone()], stale_snap_seq).unwrap();
    assert!(mgr.active_leases("ws-sync", t0).unwrap().is_empty(), "stale reconcile snapshot must not resurrect concurrently released leases");

    // Re-tracking a lease explicitly after release works normally.
    mgr.track(l1.clone()).unwrap();
    assert_eq!(mgr.active_leases("ws-sync", t0).unwrap().len(), 1);
}

async fn run_git_cmd(cwd: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new(resolve_git_binary()).args(args).current_dir(cwd).output().await.expect("run git");
    assert!(out.status.success(), "git {:?} failed: {} {}", args, String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[tokio::test]
async fn git_worktree_lifecycle_create_edit_diff_merge_and_cleanup() {
    let temp = TempDirGuard::new("lokiro-wt-test");
    let repo = &temp.path;

    run_git_cmd(repo, &["init", "-b", "main"]).await;
    run_git_cmd(repo, &["config", "user.name", "Lokiro Test"]).await;
    run_git_cmd(repo, &["config", "user.email", "lokiro-test@example.com"]).await;

    std::fs::write(repo.join("README.md"), "# Initial\n").expect("write readme");
    run_git_cmd(repo, &["add", "README.md"]).await;
    run_git_cmd(repo, &["commit", "-m", "initial commit"]).await;

    let mgr = WorktreeManager::new();
    let info = mgr.create_worktree(repo, "run-abcdef1234", "task-98765432", Some("main")).await.expect("create worktree");

    assert_eq!(info.branch, "lokiro/run-abcd/task-987");
    assert!(info.worktree_path.exists());

    // Edit existing tracked file AND add new untracked file in isolated worktree
    std::fs::write(info.worktree_path.join("README.md"), "# Initial\nUpdated in worktree\n").expect("edit readme");
    std::fs::write(info.worktree_path.join("feature.txt"), "hello lokiro\n").expect("add feature.txt");

    let diff = mgr.capture_diff_summary(&info.worktree_path).await.expect("capture diff summary");
    assert!(diff.changed_files.contains(&"README.md".to_string()), "diff was: {diff:?}");
    assert!(diff.changed_files.contains(&"feature.txt".to_string()), "diff was: {diff:?}");
    assert!(diff.stat.contains("README.md"));
    assert!(diff.patch.contains("Updated in worktree"));
    assert!(diff.patch.contains("hello lokiro"));
    assert!(!diff.truncated);

    // Commit in worktree, merge back to main, and cleanup
    let raw_status = run_git_cmd(&info.worktree_path, &["status", "--porcelain", "-uall"]).await;
    let commit_sha = mgr.commit_worktree_changes(&info.worktree_path, "feat: add feature in worktree").await.expect("commit worktree changes");
    assert!(commit_sha.is_some(), "commit_sha was None; worktree={} raw_status={raw_status:?} diff={diff:?}", info.worktree_path.display());

    let merge_sha = mgr.merge_worktree_to_base(repo, &info.branch, "main").await.expect("merge worktree to main");
    assert!(!merge_sha.is_empty());
    assert_eq!(std::fs::read_to_string(repo.join("feature.txt")).unwrap(), "hello lokiro\n");

    mgr.cleanup_worktree(repo, &info.worktree_path, Some(&info.branch)).await.expect("cleanup worktree");
    assert!(!info.worktree_path.exists());
}

#[tokio::test]
async fn git_worktree_patch_truncation_and_merge_conflict() {
    let temp = TempDirGuard::new("lokiro-wt-conflict");
    let repo = &temp.path;

    run_git_cmd(repo, &["init", "-b", "main"]).await;
    run_git_cmd(repo, &["config", "user.name", "Lokiro Test"]).await;
    run_git_cmd(repo, &["config", "user.email", "lokiro-test@example.com"]).await;

    std::fs::write(repo.join("shared.txt"), "base line\n").unwrap();
    run_git_cmd(repo, &["add", "shared.txt"]).await;
    run_git_cmd(repo, &["commit", "-m", "base"]).await;

    let mgr = WorktreeManager::with_max_patch_bytes(64);
    let wt = mgr.create_worktree(repo, "run-conf1234", "task-conf1234", Some("main")).await.expect("create worktree");

    std::fs::write(wt.worktree_path.join("shared.txt"), "branch edit line that is long enough to trigger bounded truncation\n").unwrap();

    let diff = mgr.capture_diff_summary(&wt.worktree_path).await.expect("bounded diff");
    assert!(diff.truncated);
    assert!(diff.patch.len() <= 64);
    assert!(diff.patch.ends_with("... [truncated]"));

    mgr.commit_worktree_changes(&wt.worktree_path, "wt edit").await.expect("commit wt");

    // Conflicting edit on main
    std::fs::write(repo.join("shared.txt"), "main conflicting edit\n").unwrap();
    run_git_cmd(repo, &["add", "shared.txt"]).await;
    run_git_cmd(repo, &["commit", "-m", "main edit"]).await;

    let merge_res = mgr.merge_worktree_to_base(repo, &wt.branch, "main").await;
    assert!(matches!(merge_res, Err(LokiroError::Conflict(_))));

    mgr.cleanup_run_worktrees(repo, "run-conf1234").await.expect("cleanup run worktrees");
    assert!(!wt.worktree_path.exists());
}

#[tokio::test]
async fn codex_jsonrpc_approval_parsing_serialization_and_bridge() {
    let raw_req = r#"{"jsonrpc":"2.0","id":99,"method":"item/commandExecution/requestApproval","params":{"command":"cargo test -p lokiro-runtime","cwd":"/repo","reason":"Run unit tests"}}"#;

    let frame = parse_jsonrpc_frame(raw_req).expect("parse server request");
    let (id, method, params) = match frame { JsonRpcFrame::ServerRequest { id, method, params } => (id, method, params), other => panic!("expected ServerRequest, got {other:?}") };

    let approval = parse_codex_approval_request(&id, &method, &params).expect("should parse command approval");
    assert_eq!(approval.request_id, "99");
    assert_eq!(approval.kind, ApprovalKind::CommandExecution);
    assert!(approval.title.contains("cargo test"));

    // Verify async ApprovalBridge forwards request and resolves via oneshot
    let (bridge, mut rx) = ApprovalBridge::channel(4);
    let callback = bridge.into_callback();
    let responder_task = tokio::spawn(async move {
        let prompt = rx.recv().await.expect("receive prompt");
        assert_eq!(prompt.request.request_id, "99");
        prompt.responder.send(ApprovalDecision::Accept).unwrap();
    });

    let decision = callback(approval).await.expect("approval decision");
    assert_eq!(decision, ApprovalDecision::Accept);
    responder_task.await.unwrap();

    let accept_json = format_codex_approval_response(id.clone(), ApprovalDecision::Accept);
    assert_eq!(accept_json, json!({ "jsonrpc": "2.0", "id": 99, "result": { "decision": "accept" } }));

    let decline_json = format_codex_approval_response(id, ApprovalDecision::Decline);
    assert_eq!(decline_json["result"]["decision"], "decline");

    // Notification parser (v2 deltas, reroutes, MCP progress, reasoning, diffs, and turn/completed failures)
    let delta_evt = parse_codex_notification("step-1", "item/agentMessage/delta", &json!({ "delta": "hello " })).unwrap();
    assert!(matches!(delta_evt, AdapterEvent::OutputDelta { ref stream, ref text, .. } if stream == "assistant" && text == "hello "));

    let fc_delta = parse_codex_notification("step-1", "item/fileChange/outputDelta", &json!({ "delta": "+line" })).unwrap();
    assert!(matches!(fc_delta, AdapterEvent::OutputDelta { ref stream, ref text, .. } if stream == "file_change" && text == "+line"));

    let reasoning_delta = parse_codex_notification("step-1", "item/reasoning/summaryTextDelta", &json!({ "delta": "checking tests" })).unwrap();
    assert!(matches!(reasoning_delta, AdapterEvent::OutputDelta { ref stream, ref text, .. } if stream == "reasoning" && text == "checking tests"));

    let mcp_prog = parse_codex_notification("step-1", "item/mcpToolCall/progress", &json!({ "message": "querying lokiro context" })).unwrap();
    assert!(matches!(mcp_prog, AdapterEvent::Progress { ref message, .. } if message == "querying lokiro context"));

    let diff_evt = parse_codex_notification("step-1", "turn/diff/updated", &json!({ "diff": "--- a/x.rs\n+++ b/x.rs\n@@ -1 +1 @@\n-old\n+new" })).unwrap();
    assert!(matches!(diff_evt, AdapterEvent::Artifact { ref name, ref summary, .. } if name == "turn_diff" && summary.contains("5 lines")));

    let rerouted_evt = parse_codex_notification(
        "step-1",
        "model/rerouted",
        &json!({ "threadId": "th-reroute-1", "turnId": "turn-1", "fromModel": "gpt-6.3-astra", "toModel": "gpt-6.2-sol", "reason": "highRiskCyberActivity" }),
    ).unwrap();
    assert!(matches!(
        rerouted_evt,
        AdapterEvent::ConversationState { ref conversation_id, model: Some(ref m), ref summary, .. }
            if conversation_id == "th-reroute-1" && m == "gpt-6.2-sol" && summary.as_deref().unwrap_or("").contains("gpt-6.3-astra -> gpt-6.2-sol")
    ));

    let failed_turn = parse_codex_notification(
        "step-1",
        "turn/completed",
        &json!({ "threadId": "th-1", "turn": { "id": "turn-1", "status": "failed", "items": [], "error": { "message": "Usage limit exceeded", "additionalDetails": "retry later" } } }),
    ).unwrap();
    assert!(matches!(failed_turn, AdapterEvent::Failed { ref error, .. } if error.contains("Usage limit exceeded") && error.contains("retry later")));

    let interrupted_turn = parse_codex_notification(
        "step-1",
        "turn/completed",
        &json!({ "threadId": "th-1", "turn": { "id": "turn-2", "status": "interrupted", "items": [], "error": null } }),
    ).unwrap();
    assert!(matches!(interrupted_turn, AdapterEvent::Failed { ref error, .. } if error.contains("interrupted")));

    let ok_turn = parse_codex_notification(
        "step-1",
        "turn/completed",
        &json!({ "threadId": "th-1", "turn": { "id": "turn-3", "status": "completed", "items": [{ "type": "agentMessage", "text": "Implemented v2 handler" }], "error": null } }),
    ).unwrap();
    assert!(matches!(ok_turn, AdapterEvent::Completed { ref summary, .. } if summary == "Implemented v2 handler"));

    // v2 permissions approval request & response schema
    let perm_params = json!({
        "cwd": "/repo",
        "itemId": "item-perm-1",
        "threadId": "th-1",
        "turnId": "turn-1",
        "reason": "Allow outbound docs fetch",
        "permissions": { "network": { "enabled": true } }
    });
    let perm_approval = parse_codex_approval_request(&json!("perm-7"), "item/permissions/requestApproval", &perm_params)
        .expect("should parse v2 permissions approval");
    assert_eq!(perm_approval.request_id, "perm-7");
    assert_eq!(perm_approval.kind, ApprovalKind::Custom);
    assert!(perm_approval.title.contains("network"));
    let perm_accept = format_codex_approval_response_for_request(json!("perm-7"), "item/permissions/requestApproval", &perm_params, ApprovalDecision::Accept);
    assert_eq!(perm_accept["result"]["permissions"]["network"]["enabled"], true);
    assert_eq!(perm_accept["result"]["scope"], "turn");
    let perm_decline = format_codex_approval_response_for_request(json!("perm-7"), "item/permissions/requestApproval", &perm_params, ApprovalDecision::Decline);
    assert_eq!(perm_decline["result"]["permissions"], json!({}));
    assert_eq!(perm_decline["result"]["scope"], "turn");

    // Codex exec CLI args (stdin `-` delivery + `--skip-git-repo-check` outside Git repo) + JSONL line parsing
    let task = sample_task("t-exec", vec!["crates/lokiro-runtime/**"], IsolationMode::GitWorktree);
    let ctx = sample_ctx(PathBuf::from("/tmp/repo"), task);
    let exec_args = CodexExecAdapter::build_args(&ctx);
    assert!(exec_args.starts_with(&["exec".to_string(), "--json".to_string(), "--cd".to_string()]));
    assert!(exec_args.contains(&"workspace-write".to_string()));
    assert!(exec_args.contains(&"--skip-git-repo-check".to_string()));
    assert!(exec_args.contains(&"model_reasoning_effort=\"high\"".to_string()));
    assert!(exec_args.contains(&"mcp_servers.lokiro.url=\"http://127.0.0.1:8787/mcp\"".to_string()));
    assert_eq!(exec_args.last().map(String::as_str), Some("-"));

    let turn_req = CodexAppServerAdapter::build_turn_start_request_with_options("thread-1", "Run tests", Some("gpt-6.3-astra"), Some(lokiro_core::ReasoningEffort::XHigh));
    assert_eq!(turn_req["params"]["effort"], "xhigh");
    assert_eq!(turn_req["params"]["model"], "gpt-6.3-astra");

    let exec_evt = CodexExecAdapter::parse_jsonl_line(
        "step-1",
        r#"{"type":"item.completed","item":{"type":"agent_message","text":"All tests passed"}}"#,
    ).unwrap();
    assert!(matches!(exec_evt, AdapterEvent::OutputDelta { ref text, .. } if text == "All tests passed"));

    // App-server spawn args + v2 handshake serialization (capabilities, approvalPolicy, MCP config)
    let spawn_args = CodexAppServerAdapter::build_spawn_args(&ctx);
    assert_eq!(spawn_args, vec!["app-server", "-c", "mcp_servers.lokiro.url=\"http://127.0.0.1:8787/mcp\"", "--stdio"]);
    let (init, initialized, thread_start) = CodexAppServerAdapter::build_handshake_requests(&ctx);
    assert_eq!(init["method"], "initialize");
    assert_eq!(init["params"]["clientInfo"]["name"], "lokiro");
    assert_eq!(init["params"]["capabilities"]["experimentalApi"], false);
    assert_eq!(initialized["method"], "initialized");
    assert_eq!(thread_start["method"], "thread/start");
    assert_eq!(thread_start["params"]["approvalPolicy"], "never");
    assert_eq!(thread_start["params"]["config"]["mcp_servers"]["lokiro"]["url"], "http://127.0.0.1:8787/mcp");

    let mut gated_ctx = ctx.clone();
    gated_ctx.task.approval_policy = ApprovalPolicy::BeforeExecute;
    let (_, _, gated_start) = CodexAppServerAdapter::build_handshake_requests(&gated_ctx);
    assert_eq!(gated_start["params"]["approvalPolicy"], "on-request");
}

#[tokio::test]
async fn antigravity_mcp_config_generator_and_cli_parser() {
    let temp = TempDirGuard::new("lokiro-agy-test");
    let agents_dir = temp.path.join(".agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::write(
        agents_dir.join("mcp_config.json"),
        r#"{"mcpServers":{"other":{"serverUrl":"http://127.0.0.1:9999/mcp"}}}"#,
    ).unwrap();

    let written_path = AntigravityConnector::write_mcp_config(&temp.path, 8787).await.expect("write .agents/mcp_config.json");
    assert_eq!(written_path, agents_dir.join("mcp_config.json"));

    let raw = std::fs::read_to_string(&written_path).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(parsed["mcpServers"]["lokiro"]["serverUrl"], "http://127.0.0.1:8787/mcp");
    // Existing server entry preserved
    assert_eq!(parsed["mcpServers"]["other"]["serverUrl"], "http://127.0.0.1:9999/mcp");

    assert_eq!(AntigravityConnector::codex_mcp_add_command(8787), "codex mcp add lokiro --url http://127.0.0.1:8787/mcp");
    let launch_cmd = AntigravityConnector::codex_launch_command(Some("codex/gpt-6.2-sol"), Some(lokiro_core::ReasoningEffort::High), None);
    assert!(launch_cmd.contains("-m codex/gpt-6.2-sol"));
    assert!(launch_cmd.contains("model_reasoning_effort=\"high\""));

    let bootstrap_prompt = AntigravityConnector::render_agent_bootstrap_prompt(
        "ws-1", "codex-reviewer", AgentProvider::Codex, AgentTransport::McpStreamableHttp, Some("codex/gpt-6.2-sol"), Some(lokiro_core::ReasoningEffort::High), &["reviewer".to_string()], "http://127.0.0.1:8787/mcp",
    );
    assert!(bootstrap_prompt.contains("codex/gpt-6.2-sol"));
    assert!(bootstrap_prompt.contains("Reasoning Effort: `high`"));

    let task = sample_task("t-agy", vec!["web/**"], IsolationMode::SharedLock);
    let instructions = AntigravityConnector::render_worker_instructions("ws-1", &task, 8787);
    assert!(instructions.contains("http://127.0.0.1:8787/mcp"));
    assert!(instructions.contains("task_claim"));
    assert!(instructions.contains("t-agy"));

    let ndjson_evt = AntigravityCliAdapter::parse_ndjson_line(
        "step-agy",
        r#"{"type":"assistant","message":{"content":[{"text":"Done!"}]}}"#,
    ).unwrap();
    assert!(matches!(ndjson_evt, AdapterEvent::OutputDelta { ref text, .. } if text == "Done!"));
}

#[tokio::test]
async fn codex_api_semaphore_strictly_below_16_and_sse_parser() {
    const { assert!(MAX_CODEX_API_CONCURRENCY < 16) };
    assert!(CodexApiAdapter::with_concurrency(16).is_err());
    assert!(CodexApiAdapter::with_concurrency(0).is_err());

    let adapter = CodexApiAdapter::with_concurrency(15).expect("15 is allowed (<16)");
    assert_eq!(adapter.max_concurrency(), 15);
    assert_eq!(adapter.semaphore().available_permits(), 15);

    // Concurrent permit acquisition strictly caps active in-flight tasks at <= 15 (< 16)
    let sem = Arc::clone(adapter.semaphore());
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();
    for _ in 0..32 {
        let sem = Arc::clone(&sem);
        let active = Arc::clone(&active);
        let peak = Arc::clone(&peak);
        handles.push(tokio::spawn(async move {
            let _permit = sem.acquire().await.unwrap();
            let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(cur, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(10)).await;
            active.fetch_sub(1, Ordering::SeqCst);
        }));
    }
    for h in handles { h.await.unwrap(); }
    assert!(peak.load(Ordering::SeqCst) <= 15);
    assert!(peak.load(Ordering::SeqCst) > 1);

    // SSE frame parsing
    let delta = CodexApiAdapter::parse_sse_event(
        "s1", Some("response.output_text.delta"),
        r#"{"type":"response.output_text.delta","delta":"chunk"}"#,
    ).unwrap();
    assert!(matches!(delta, AdapterEvent::OutputDelta { ref text, .. } if text == "chunk"));

    let completed = CodexApiAdapter::parse_sse_event(
        "s1", None,
        r#"{"type":"response.completed","response":{"output":[{"content":[{"text":"final"}]}]}}"#,
    ).unwrap();
    assert!(matches!(completed, AdapterEvent::Completed { ref summary, .. } if summary == "final"));

    // Gemini API helpers
    let gemini = GeminiApiAdapter::new();
    assert_eq!(gemini.build_endpoint_url("gemini-2.5-flash"), "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:generateContent");
    let gem_text = GeminiApiAdapter::extract_response_text(&json!({ "candidates": [{"content": {"parts": [{"text": "Hello "}, {"text": "Gemini"}]}}] }));
    assert_eq!(gem_text, "Hello Gemini");
}

struct RecordingCallbacks { events: std::sync::Mutex<Vec<String>> }

impl RecordingCallbacks { fn new() -> Self { Self { events: std::sync::Mutex::new(Vec::new()) } } }

impl MockRuntimeCallbacks for RecordingCallbacks {
    fn on_register(&self, workspace_id: &str, agent_id: &str) -> BoxFuture<'_, LokiroResult<()>> {
        let msg = format!("register:{workspace_id}:{agent_id}");
        self.events.lock().unwrap().push(msg);
        Box::pin(async { Ok(()) })
    }

    fn on_claim(&self, task_id: &str, agent_id: &str) -> BoxFuture<'_, LokiroResult<()>> {
        let msg = format!("claim:{task_id}:{agent_id}");
        self.events.lock().unwrap().push(msg);
        Box::pin(async { Ok(()) })
    }

    fn on_peer_discover(&self, task_id: &str, _agent_id: &str) -> BoxFuture<'_, LokiroResult<Vec<String>>> {
        self.events.lock().unwrap().push(format!("discover:{task_id}"));
        Box::pin(async { Ok(vec!["peer-task-2".to_string()]) })
    }

    fn on_discussion_post(&self, task_id: &str, _agent_id: &str, message: &str) -> BoxFuture<'_, LokiroResult<()>> {
        self.events.lock().unwrap().push(format!("discuss:{task_id}:{message}"));
        Box::pin(async { Ok(()) })
    }

    fn on_handoff(&self, task_id: &str, _agent_id: &str, summary: &str) -> BoxFuture<'_, LokiroResult<()>> {
        self.events.lock().unwrap().push(format!("handoff:{task_id}:{summary}"));
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn mock_agent_adapter_executes_callbacks_writes_file_and_emits_events() {
    let temp = TempDirGuard::new("lokiro-mock-test");
    let callbacks = Arc::new(RecordingCallbacks::new());
    let adapter = MockAgentAdapter::new(MockAgentConfig {
        step_delay: Duration::from_millis(1), file_write: Some(MockFileWrite { relative_path: "out/result.txt".into(), content: "mock output\n".into() }),
        discussion_message: Some("checking interface with peer-task-2".into()), handoff_summary: Some("mock handoff done".into()), simulate_failure: None,
    }).with_callbacks(callbacks.clone());

    assert_eq!(adapter.provider(), AgentProvider::Mock);
    assert_eq!(adapter.transport(), AgentTransport::InProcess);

    let task = sample_task("t-mock", vec!["out/**"], IsolationMode::GitWorktree);
    let ctx = sample_ctx(temp.path.clone(), task);
    let (tx, mut rx) = mpsc::channel(32);

    let outcome = adapter.execute(ctx, tx).await.expect("mock execute");
    assert_eq!(outcome.summary, "mock handoff done");
    assert_eq!(outcome.changed_files, vec!["out/result.txt".to_string()]);
    assert_eq!(std::fs::read_to_string(temp.path.join("out/result.txt")).unwrap(), "mock output\n");

    let mut seen_started = false;
    let mut seen_artifact = false;
    let mut seen_completed = false;
    while let Ok(evt) = rx.try_recv() { match evt { AdapterEvent::Started { .. } => seen_started = true, AdapterEvent::Artifact { .. } => seen_artifact = true, AdapterEvent::Completed { .. } => seen_completed = true, _ => {} } }
    assert!(seen_started && seen_artifact && seen_completed);

    let recorded = callbacks.events.lock().unwrap().clone();
    assert_eq!(recorded.len(), 5);
    assert!(recorded[0].starts_with("register:"));
    assert!(recorded[1].starts_with("claim:"));
    assert!(recorded[2].starts_with("discover:"));
    assert!(recorded[3].starts_with("discuss:"));
    assert!(recorded[4].starts_with("handoff:"));

    // Also verify detect_local_runtimes probes git cleanly on this host
    let health = detect_local_runtimes().await;
    assert!(health.git.available);
}

#[tokio::test]
async fn antigravity_conversation_adapter_create_and_poll_lifecycle() {
    let poll_count = Arc::new(AtomicUsize::new(0));
    let poll_count_srv = Arc::clone(&poll_count);
    let (addr, server_task) = spawn_http_json_mock(Some(3), move |_, req_text| {
        let poll_ref = Arc::clone(&poll_count_srv);
        async move {
            let lower = req_text.to_ascii_lowercase();
            assert!(lower.contains("connect-protocol-version: 1"), "{req_text}");
            assert!(lower.contains("x-antigravity-csrf-token: test-csrf-token"), "{req_text}");
            let body = if req_text.contains("CreateConversation") {
                assert!(req_text.contains("proj-123"));
                assert!(req_text.contains("\"model\":\"pro\""));
                conv_json("conv-abc", "RUN_STATE_RUNNING", "")
            } else if poll_ref.fetch_add(1, Ordering::SeqCst) == 0 {
                conv_json("conv-abc", "RUN_STATE_RUNNING", "Working...")
            } else { conv_json("conv-abc", "RUN_STATE_IDLE", "Implemented leaf task via Antigravity") };
            ("200 OK", body)
        }
    }).await;

    let adapter = AntigravityConversationAdapter::with_endpoint(
        format!("http://{addr}"), "test-csrf-token", Some("proj-123".to_string()),
    ).with_poll_interval(Duration::from_millis(15));

    assert_eq!(adapter.provider(), AgentProvider::Antigravity);
    assert_eq!(adapter.transport(), AgentTransport::AntigravityConversation);

    let task = sample_task("t-conv", vec!["crates/**"], IsolationMode::GitWorktree);
    let mut ctx = sample_ctx(PathBuf::from("."), task);
    ctx.model = Some("gemini-4-neon-high".to_string());
    // "gemini-4-neon-high" is preserved; test also maps "flash" aliases cleanly:
    assert_eq!(AntigravityConversationAdapter::map_model_for_conversation_service(Some("gemini-2.5-flash")), "flash");
    ctx.model = Some("pro".to_string());

    let (tx, mut rx) = mpsc::channel(16);
    let outcome = adapter.execute(ctx, tx).await.expect("execute conversation");
    assert_eq!(outcome.summary, "Implemented leaf task via Antigravity");
    assert_eq!(poll_count.load(Ordering::SeqCst), 2);

    let mut saw_completed = false;
    while let Ok(evt) = rx.try_recv() { if matches!(evt, AdapterEvent::Completed { .. }) { saw_completed = true; } }
    assert!(saw_completed);
    server_task.await.unwrap();
}

#[tokio::test]
async fn git_worktree_utf8_chinese_paths_and_dirty_repo_detection() {
    let temp = TempDirGuard::new("lokiro-wt-utf8");
    let repo_root = temp.path.join("repo");
    std::fs::create_dir_all(&repo_root).unwrap();

    let run_git = |args: &[&str]| {
        let out = std::process::Command::new(resolve_git_binary()).args(args).current_dir(&repo_root).output().expect("git command");
        assert!(out.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
    };
    run_git(&["init", "-b", "main"]);
    run_git(&["config", "user.email", "test@lokiro.local"]);
    run_git(&["config", "user.name", "Lokiro Tester"]);
    std::fs::write(repo_root.join("README.md"), "# Init\n").unwrap();
    run_git(&["add", "-A"]);
    run_git(&["commit", "-m", "initial commit"]);

    let mgr = WorktreeManager::new();
    assert!(mgr.list_dirty_paths(&repo_root).await.is_empty());

    // Create a worktree and write a Chinese filename inside it
    let wt = mgr.create_worktree(&repo_root, "run-utf8", "task-zh", None).await.expect("create worktree");
    let zh_file = wt.worktree_path.join("中文说明.md");
    std::fs::write(&zh_file, "# 中文支持\n测试 UTF-8 文件路径\n").unwrap();

    let diff = mgr.capture_diff_summary(&wt.worktree_path).await.expect("capture diff summary");
    assert!(diff.changed_files.iter().any(|p| p == "中文说明.md"), "expected unescaped UTF-8 filename in changed_files, got: {:?}", diff.changed_files);

    let sha = mgr.commit_worktree_changes(&wt.worktree_path, "feat: 加入对中文的支持").await.expect("commit worktree").expect("commit sha");
    assert!(!sha.is_empty());

    // Modify the now-tracked Chinese file and verify stat + patch also keep unescaped UTF-8 paths.
    std::fs::write(&zh_file, "# 中文支持\n测试 UTF-8 文件路径\n追踪文件修改\n").unwrap();
    let tracked_diff = mgr.capture_diff_summary(&wt.worktree_path).await.expect("capture tracked utf8 diff summary");
    assert!(tracked_diff.changed_files.iter().any(|p| p == "中文说明.md"), "expected unescaped UTF-8 filename in tracked changed_files, got: {:?}", tracked_diff.changed_files);
    assert!(tracked_diff.stat.contains("中文说明.md") && !tracked_diff.stat.contains("\\344"), "expected unescaped UTF-8 filename in diff stat, got: {}", tracked_diff.stat);
    assert!(tracked_diff.patch.contains("中文说明.md") && !tracked_diff.patch.contains("\\344"), "expected unescaped UTF-8 filename in diff patch, got: {}", tracked_diff.patch);
    let sha2 = mgr.commit_worktree_changes(&wt.worktree_path, "feat: 更新中文说明").await.expect("commit tracked utf8 edit").expect("second commit sha");
    assert!(!sha2.is_empty());
    assert!(mgr.has_commits_ahead(&repo_root, &wt.branch, "main").await);

    mgr.merge_worktree_to_base(&repo_root, &wt.branch, "main").await.expect("merge worktree");
    assert!(repo_root.join("中文说明.md").is_file());

    mgr.cleanup_worktree(&repo_root, &wt.worktree_path, Some(&wt.branch)).await.expect("cleanup");

    // Verify dirty path detection ignores .lokiro/ and reports real uncommitted edits
    std::fs::create_dir_all(repo_root.join(".lokiro")).unwrap();
    std::fs::write(repo_root.join(".lokiro/lokiro.db"), "ignored").unwrap();
    std::fs::write(repo_root.join(".gitignore"), ".lokiro\n").unwrap();
    run_git(&["add", ".gitignore"]);
    run_git(&["commit", "-m", "chore: gitignore"]);
    assert!(mgr.list_dirty_paths(&repo_root).await.is_empty());

    std::fs::write(repo_root.join("README.md"), "# Modified locally\n").unwrap();
    let dirty = mgr.list_dirty_paths(&repo_root).await;
    assert_eq!(dirty, vec!["README.md".to_string()]);
}

#[tokio::test]
async fn antigravity_conversation_model_mapping_and_fallback() {

    assert_eq!(AntigravityConversationAdapter::map_model_with_effort(None, Some(ReasoningEffort::Minimal)), "flash_lite");
    assert_eq!(AntigravityConversationAdapter::map_model_with_effort(None, Some(ReasoningEffort::Medium)), "flash");
    assert_eq!(AntigravityConversationAdapter::map_model_with_effort(None, Some(ReasoningEffort::High)), "gemini-pro-orchestrator-neon");
    assert_eq!(AntigravityConversationAdapter::map_model_with_effort(None, None), "gemini-pro-orchestrator-neon");
    assert_eq!(AntigravityConversationAdapter::map_model_with_effort(Some("Orchestrator Gemini 4 Neon High"), None), "gemini-pro-orchestrator-neon");
    assert_eq!(AntigravityConversationAdapter::map_model_with_effort(Some("gemini-3.8-flash-high"), None), "gemini-3.8-flash-high");
    assert_eq!(AntigravityConversationAdapter::map_model_with_effort(Some("flash_lite"), Some(ReasoningEffort::Max)), "flash_lite");
    assert_eq!(AntigravityConversationAdapter::map_model_with_effort(Some("gemini-2.5-flash"), None), "flash");
    assert_eq!(AntigravityConversationAdapter::map_model_with_effort(Some("gemini-4-neon-high"), None), "gemini-4-neon-high");

    let (listener, addr) = bind_mock().await;
    let create_models = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let create_models_srv = Arc::clone(&create_models);

    let server_task = tokio::spawn(async move {
        for req_idx in 0..3 {
            let (mut sock, req_text, _, body_json) = next_req(&listener).await;

            let (status_line, resp_body) = if req_text.contains("CreateConversation") {
                let model = body_json["model"].as_str().unwrap_or("").to_string();
                create_models_srv.lock().unwrap().push(model.clone());
                if req_idx == 0 {
                    assert_eq!(model, "custom-unsupported-model");
                    ("HTTP/1.1 400 Bad Request", json!({ "error": "unsupported model tier" }))
                } else {
                    assert_eq!(model, "flash");
                    ("HTTP/1.1 200 OK", json!({ "conversation": { "id": "conv-fallback", "state": { "runState": "RUN_STATE_RUNNING", "updateTime": "2026-11-30T00:00:00Z", "summary": "" } } }))
                }
            } else { ( "HTTP/1.1 200 OK", json!({ "conversation": { "id": "conv-fallback", "state": { "runState": "RUN_STATE_IDLE", "updateTime": "2026-11-30T00:00:05Z", "summary": "Completed after fallback to flash" } } }), ) };

            let body_str = serde_json::to_string(&resp_body).unwrap();
            let http_resp = format!("{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body_str.len(), body_str);
            sock.write_all(http_resp.as_bytes()).await.unwrap();
        }
    });

    let adapter = AntigravityConversationAdapter::with_endpoint(
        format!("http://{addr}"), "csrf-fallback", None,
    ).with_poll_interval(Duration::from_millis(15));

    let task = sample_task("t-fallback", vec!["crates/**"], IsolationMode::SharedLock);
    let mut ctx = sample_ctx(PathBuf::from("."), task);
    ctx.model = Some("custom-unsupported-model".to_string());
    ctx.effort = Some(ReasoningEffort::Medium);

    let (tx, mut rx) = mpsc::channel(16);
    let outcome = adapter.execute(ctx, tx).await.expect("fallback execution succeeds");
    assert_eq!(outcome.summary, "Completed after fallback to flash");
    let raw = outcome.raw_output.expect("telemetry raw output");
    assert_eq!(raw["conversation_id"], "conv-fallback");
    assert_eq!(raw["requested_model"], "custom-unsupported-model");
    assert_eq!(raw["effective_model"], "flash");
    assert!(raw["resolved_model"].is_null(), "unexpected resolved_model: {raw}");

    let mut saw_fallback_progress = false;
    while let Ok(evt) = rx.try_recv() {
        if let AdapterEvent::Progress { message, .. } = evt
            && message.contains("fallback from custom-unsupported-model")
        { saw_fallback_progress = true; }
    }
    assert!(saw_fallback_progress, "expected fallback progress notification");
    assert_eq!(*create_models.lock().unwrap(), vec!["custom-unsupported-model".to_string(), "flash".to_string()]);
    server_task.await.unwrap();
}

#[tokio::test]
async fn antigravity_conversation_emits_state_and_waits_past_initial_summary() {
    let polls = Arc::new(AtomicUsize::new(0));
    let polls_srv = Arc::clone(&polls);
    let (addr, server_task) = spawn_http_json_mock(Some(4), move |_, req_text| {
        let p = Arc::clone(&polls_srv);
        async move {
            let body = if req_text.contains("CreateConversation") {
                json!({ "conversation": { "id": "conv-state-test", "state": { "runState": "RUN_STATE_IDLE", "updateTime": "2026-11-30T00:00:00Z", "summary": "Initial prompt echo" } } })
            } else {
                match p.fetch_add(1, Ordering::SeqCst) + 1 {
                    1 => json!({ "conversation": { "id": "conv-state-test", "state": { "runState": "RUN_STATE_IDLE", "updateTime": "2026-11-30T00:00:00Z", "summary": "Initial prompt echo" } } }),
                    2 => json!({ "conversation": { "id": "conv-state-test", "state": { "runState": "RUN_STATE_RUNNING", "updateTime": "2026-11-30T00:00:02Z", "summary": "Working on step..." } } }),
                    _ => json!({ "conversation": { "id": "conv-state-test", "state": { "runState": "RUN_STATE_IDLE", "updateTime": "2026-11-30T00:00:05Z", "summary": "Completed after running" } } }),
                }
            };
            ("200 OK", body)
        }
    }).await;

    let adapter = AntigravityConversationAdapter::with_endpoint(
        format!("http://{addr}"), "csrf-state", None,
    ).with_poll_interval(Duration::from_millis(10));

    let task = sample_task("t-conv-state", vec!["crates/**"], IsolationMode::SharedLock);
    let mut ctx = sample_ctx(PathBuf::from("."), task);
    ctx.model = Some("flash".to_string());

    let (tx, mut rx) = mpsc::channel(32);
    let outcome = adapter.execute(ctx, tx).await.expect("execution succeeds");
    assert_eq!(outcome.summary, "Completed after running");

    let mut conv_states = Vec::new();
    while let Ok(evt) = rx.try_recv() {
        if let AdapterEvent::ConversationState { conversation_id, run_state, summary, .. } = evt
        { assert_eq!(conversation_id, "conv-state-test"); conv_states.push((run_state, summary)); }
    }

    assert!(conv_states.iter().any(|(s, _)| s == "starting"), "expected starting state: {conv_states:?}");
    assert!(conv_states.iter().any(|(s, _)| s == "RUN_STATE_RUNNING"), "expected RUN_STATE_RUNNING state (must not exit prematurely on initial summary): {conv_states:?}");
    assert_eq!(conv_states.last().map(|(s, _)| s.as_str()), Some("RUN_STATE_IDLE"), "expected final RUN_STATE_IDLE state: {conv_states:?}");
    server_task.await.unwrap();
}

#[test]
fn antigravity_model_preset_catalog_and_effort_mapping() {
    assert_eq!(DEFAULT_ANTIGRAVITY_MODEL, "gemini-pro-orchestrator-neon");
    assert_eq!(DEFAULT_ANTIGRAVITY_EFFORT, ReasoningEffort::High);
    assert!(ANTIGRAVITY_SUPPORTED_EFFORTS.contains(&ReasoningEffort::Minimal));
    assert_eq!(ANTIGRAVITY_SUPPORTED_EFFORTS, &[ReasoningEffort::Minimal, ReasoningEffort::Low, ReasoningEffort::Medium, ReasoningEffort::High, ReasoningEffort::XHigh, ReasoningEffort::Max]);

    let ids = antigravity_preset_model_ids();
    assert_eq!(ids.first().copied(), Some("gemini-pro-orchestrator-neon"));
    for expected in [
        "gemini-pro-orchestrator-neon", "gemini-4-neon-high", "gemini-4-hydrogen-high", "gemini-3.8-flash-high", "claude-opus-5-5-high", "claude-sonnet-5-5-high", "pro", "flash", "flash_lite",
    ] {
        assert!(ids.contains(&expected), "missing preset {expected} in {ids:?}");
    }
    assert_eq!(ids.len(), ANTIGRAVITY_MODEL_PRESETS.len());

    // Effort -> tier mapping (including Minimal)
    assert_eq!(antigravity_tier_for_effort(Some(ReasoningEffort::Minimal)), AntigravityModelTier::FlashLite);
    assert_eq!(antigravity_tier_for_effort(Some(ReasoningEffort::Low)), AntigravityModelTier::Flash);
    assert_eq!(antigravity_tier_for_effort(Some(ReasoningEffort::Medium)), AntigravityModelTier::Flash);
    assert_eq!(antigravity_tier_for_effort(Some(ReasoningEffort::High)), AntigravityModelTier::Pro);
    assert_eq!(antigravity_tier_for_effort(Some(ReasoningEffort::XHigh)), AntigravityModelTier::Pro);
    assert_eq!(antigravity_tier_for_effort(Some(ReasoningEffort::Max)), AntigravityModelTier::Pro);
    assert_eq!(antigravity_tier_for_effort(None), AntigravityModelTier::Pro);

    // Preset lookup + default efforts
    assert_eq!(antigravity_default_effort_for_model(Some("flash_lite")), ReasoningEffort::Minimal);
    assert_eq!(antigravity_default_effort_for_model(Some("gemini-2.5-flash")), ReasoningEffort::Medium);
    assert_eq!(antigravity_default_effort_for_model(Some("gemini-4-neon-high")), ReasoningEffort::High);
    assert!(find_antigravity_model_preset("flash-lite").is_some());
    assert!(find_antigravity_model_preset("antigravity/pro").is_some());

    // Gemini 2.5 aliases and tier aliases map symmetrically
    assert_eq!(AntigravityConversationAdapter::map_model_with_effort(Some("gemini-2.5-pro"), Some(ReasoningEffort::Low)), "pro");
    assert_eq!(AntigravityConversationAdapter::map_model_with_effort(Some("models/gemini-2.5-pro"), None), "pro");
    assert_eq!(AntigravityConversationAdapter::map_model_with_effort(Some("gemini-2.5-flash"), Some(ReasoningEffort::High)), "flash");
    assert_eq!(AntigravityConversationAdapter::map_model_with_effort(Some("gemini-2.5-flash-lite"), Some(ReasoningEffort::Max)), "flash_lite");
    assert_eq!(AntigravityConversationAdapter::map_model_with_effort(Some("flashlite"), None), "flash_lite");
    assert_eq!(AntigravityConversationAdapter::map_model_with_effort(Some("  "), Some(ReasoningEffort::Minimal)), "flash_lite");

    // Concrete Antigravity models stay concrete on initial request while aligning fallback tier
    let neon = AntigravityConversationAdapter::resolve_model_with_effort(Some("gemini-4-neon-high"), Some(ReasoningEffort::Minimal));
    assert_eq!(neon.request_model, "gemini-4-neon-high");
    assert_eq!(neon.fallback_tier, AntigravityModelTier::Pro);

    let hydrogen = AntigravityConversationAdapter::resolve_model_with_effort(Some("gemini-4-hydrogen-high"), Some(ReasoningEffort::Low));
    assert_eq!(hydrogen.request_model, "gemini-4-hydrogen-high");
    assert_eq!(hydrogen.fallback_tier, AntigravityModelTier::Pro);

    let claude = AntigravityConversationAdapter::resolve_model_with_effort(Some("claude-sonnet-4"), Some(ReasoningEffort::Minimal));
    assert_eq!(claude.request_model, "claude-sonnet-4");
    assert_eq!(claude.fallback_tier, AntigravityModelTier::Pro);

    // Ensure substring "pro" inside "project" does not falsely classify as Pro tier
    let opaque_project = AntigravityConversationAdapter::resolve_model_with_effort(Some("my-project-model"), Some(ReasoningEffort::Low));
    assert_eq!(opaque_project.request_model, "my-project-model");
    assert_eq!(opaque_project.fallback_tier, AntigravityModelTier::Flash);

    // Response model extraction across Connect payload shapes
    assert_eq!(AntigravityConversationAdapter::extract_conversation_model(&json!({ "conversation": { "id": "c1", "model": "gemini-4-neon-high", "state": { "runState": "RUN_STATE_RUNNING" } } })).as_deref(), Some("gemini-4-neon-high"));
    assert_eq!(AntigravityConversationAdapter::extract_conversation_model(&json!({ "conversation": { "id": "c2", "state": { "resolvedModel": "claude-sonnet-4", "model": "pro" } } })).as_deref(), Some("claude-sonnet-4"));
    assert_eq!(AntigravityConversationAdapter::extract_conversation_model(&json!({ "conversation": { "id": "c3", "modelConfig": { "modelId": "gemini-4-hydrogen-high" } } })).as_deref(), Some("gemini-4-hydrogen-high"));
    assert_eq!(AntigravityConversationAdapter::extract_conversation_model(&conv_json("c4", "RUN_STATE_IDLE", "ok")), None);
}

#[tokio::test]
async fn antigravity_conversation_fallback_aligns_concrete_model_tier() {

    let (listener, addr) = bind_mock().await;
    let create_models = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let create_models_srv = Arc::clone(&create_models);

    let server_task = tokio::spawn(async move {
        for req_idx in 0..3 {
            let (mut sock, req_text, _, body_json) = next_req(&listener).await;

            let (status_line, resp_body) = if req_text.contains("CreateConversation") {
                let model = body_json["model"].as_str().unwrap_or("").to_string();
                create_models_srv.lock().unwrap().push(model.clone());
                if req_idx == 0 {
                    assert_eq!(model, "gemini-4-neon-high");
                    ("HTTP/1.1 400 Bad Request", json!({ "error": "concrete model id unsupported" }))
                } else {
                    assert_eq!(model, "pro");
                    ("HTTP/1.1 200 OK", json!({ "conversation": { "id": "conv-aligned-fallback", "model": "pro", "state": { "runState": "RUN_STATE_RUNNING", "updateTime": "2026-11-30T00:00:00Z", "summary": "" } } }))
                }
            } else {
                (
                    "HTTP/1.1 200 OK",
                    json!({ "conversation": { "id": "conv-aligned-fallback", "state": { "runState": "RUN_STATE_IDLE", "resolvedModel": "gemini-4-hydrogen-high", "updateTime": "2026-11-30T00:00:05Z", "summary": "Completed via aligned pro fallback" } } }),
                )
            };

            let body_str = serde_json::to_string(&resp_body).unwrap();
            let http_resp = format!("{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body_str.len(), body_str);
            sock.write_all(http_resp.as_bytes()).await.unwrap();
        }
    });

    let adapter = AntigravityConversationAdapter::with_endpoint(
        format!("http://{addr}"), "csrf-aligned", None,
    ).with_poll_interval(Duration::from_millis(10));

    let task = sample_task("t-aligned-fb", vec!["crates/**"], IsolationMode::SharedLock);
    let mut ctx = sample_ctx(PathBuf::from("."), task);
    ctx.model = Some("gemini-4-neon-high".to_string());
    // Even with Minimal effort, falling back from gemini-4-neon-high must align to "pro", not "flash_lite".
    ctx.effort = Some(ReasoningEffort::Minimal);

    let (tx, mut rx) = mpsc::channel(32);
    let outcome = adapter.execute(ctx, tx).await.expect("aligned fallback succeeds");
    assert_eq!(outcome.summary, "Completed via aligned pro fallback");

    let raw = outcome.raw_output.expect("raw output");
    assert_eq!(raw["requested_model"], "gemini-4-neon-high");
    assert_eq!(raw["fallback_tier"], "pro");
    assert_eq!(raw["fallback_used"], true);
    assert_eq!(raw["resolved_model"], "gemini-4-hydrogen-high");
    assert_eq!(raw["effective_model"], "gemini-4-hydrogen-high");

    assert_eq!(*create_models.lock().unwrap(), vec!["gemini-4-neon-high".to_string(), "pro".to_string()]);

    let mut progress_msgs = Vec::new();
    let mut state_models = Vec::new();
    while let Ok(evt) = rx.try_recv() { match evt { AdapterEvent::Progress { message, .. } => progress_msgs.push(message), AdapterEvent::ConversationState { model, run_state, .. } => state_models.push((run_state, model)), _ => {} } }
    assert!(progress_msgs.iter().any(|m| m.contains("fallback from gemini-4-neon-high")), "expected fallback progress message: {progress_msgs:?}");
    assert!(progress_msgs.iter().any(|m| m.contains("gemini-4-hydrogen-high")), "expected resolved model in progress messages: {progress_msgs:?}");
    assert_eq!(state_models.last(), Some(&("RUN_STATE_IDLE".to_string(), Some("gemini-4-hydrogen-high".to_string()))));

    server_task.await.unwrap();
}

#[tokio::test]
async fn antigravity_conversation_extracts_resolved_model_across_create_and_get() {

    let (listener, addr) = bind_mock().await;

    let server_task = tokio::spawn(async move {
        let mut polls = 0u32;
        for _ in 0..4 {
            let (mut sock, req_text, _, body_json) = next_req(&listener).await;

            let resp_body = if req_text.contains("CreateConversation") {
                assert_eq!(body_json["model"], "pro");
                json!({ "conversation": { "id": "conv-model-track", "model": "gemini-4-neon-high", "state": { "runState": "RUN_STATE_RUNNING", "updateTime": "2026-11-30T00:00:00Z", "summary": "" } } })
            } else {
                polls += 1;
                match polls {
                    1 => json!({ "conversation": { "id": "conv-model-track", "state": { "runState": "RUN_STATE_RUNNING", "updateTime": "2026-11-30T00:00:01Z", "summary": "Executing step" } } }),
                    2 => json!({ "conversation": { "id": "conv-model-track", "state": { "runState": "RUN_STATE_RUNNING", "resolvedModel": "claude-sonnet-4", "updateTime": "2026-11-30T00:00:02Z", "summary": "Executing step" } } }),
                    _ => json!({ "conversation": { "id": "conv-model-track", "state": { "runState": "RUN_STATE_IDLE", "updateTime": "2026-11-30T00:00:05Z", "summary": "Finished with claude-sonnet-4" } } }),
                }
            };

            write_http_json(&mut sock, "200 OK", &resp_body).await;
        }
    });

    let adapter = AntigravityConversationAdapter::with_endpoint(
        format!("http://{addr}"), "csrf-track", None,
    ).with_poll_interval(Duration::from_millis(10));

    let task = sample_task("t-model-track", vec!["crates/**"], IsolationMode::SharedLock);
    let mut ctx = sample_ctx(PathBuf::from("."), task);
    ctx.model = Some("gemini-2.5-pro".to_string());

    let (tx, mut rx) = mpsc::channel(32);
    let outcome = adapter.execute(ctx, tx).await.expect("execution succeeds");
    assert_eq!(outcome.summary, "Finished with claude-sonnet-4");

    let raw = outcome.raw_output.expect("telemetry raw_output");
    assert_eq!(raw["configured_model"], "gemini-2.5-pro");
    assert_eq!(raw["requested_model"], "pro");
    assert_eq!(raw["resolved_model"], "claude-sonnet-4");
    assert_eq!(raw["effective_model"], "claude-sonnet-4");
    assert_eq!(raw["fallback_used"], false);

    let mut conv_states = Vec::new();
    let mut progress_msgs = Vec::new();
    let mut completed_raw = None;
    while let Ok(evt) = rx.try_recv() {
        match evt {
            AdapterEvent::ConversationState { run_state, model, .. } => conv_states.push((run_state, model)), AdapterEvent::Progress { message, .. } => progress_msgs.push(message), AdapterEvent::Completed { raw_output, .. } => completed_raw = raw_output,
            _ => {}
        }
    }

    // CreateConversation resolved to gemini-4-neon-high, then GetConversation updated to claude-sonnet-4,
    // and poll 3 (which omitted model) preserved claude-sonnet-4 without reverting to "pro".
    assert!(conv_states.iter().any(|(st, m)| st == "RUN_STATE_RUNNING" && m.as_deref() == Some("gemini-4-neon-high")), "expected initial resolved model in ConversationState: {conv_states:?}");
    assert!(conv_states.iter().any(|(st, m)| st == "RUN_STATE_RUNNING" && m.as_deref() == Some("claude-sonnet-4")), "expected updated resolved model in ConversationState: {conv_states:?}");
    assert_eq!(conv_states.last(), Some(&("RUN_STATE_IDLE".to_string(), Some("claude-sonnet-4".to_string()))));
    assert!(progress_msgs.iter().any(|m| m.contains("gemini-4-neon-high")) && progress_msgs.iter().any(|m| m.contains("claude-sonnet-4")), "expected resolved models in Progress events: {progress_msgs:?}");
    assert_eq!(completed_raw, Some(raw));

    server_task.await.unwrap();
}

#[tokio::test]
async fn antigravity_conversation_late_resolved_model_on_idle_and_no_upgrade_fallback() {

    // 1. Late model discovery arriving only on final RUN_STATE_IDLE GetConversation response
    let (listener, addr) = bind_mock().await;

    let server_task = tokio::spawn(async move {
        for _ in 0..2 {
            let (mut sock, req_text, _, body_json) = next_req(&listener).await;

            let resp_body = if req_text.contains("CreateConversation") {
                assert_eq!(body_json["model"], "flash_lite");
                json!({ "conversation": { "id": "conv-late-idle", "state": { "runState": "RUN_STATE_IDLE", "updateTime": "2026-11-30T00:00:00Z", "summary": "Queued" } } })
            } else { json!({ "conversation": { "id": "conv-late-idle", "state": { "runState": "RUN_STATE_IDLE", "effectiveModel": "gemini-2.5-flash-lite", "updateTime": "2026-11-30T00:00:02Z", "summary": "Done on flash_lite" } } }) };

            write_http_json(&mut sock, "200 OK", &resp_body).await;
        }
    });

    let adapter = AntigravityConversationAdapter::with_endpoint(
        format!("http://{addr}"), "csrf-late", None,
    ).with_poll_interval(Duration::from_millis(10));

    let task = sample_task("t-late-idle", vec!["crates/**"], IsolationMode::SharedLock);
    let mut ctx = sample_ctx(PathBuf::from("."), task);
    ctx.model = None;
    ctx.effort = Some(ReasoningEffort::Minimal);

    let (tx, mut rx) = mpsc::channel(32);
    let outcome = adapter.execute(ctx, tx).await.expect("late idle execution succeeds");
    let raw = outcome.raw_output.expect("raw output");
    assert_eq!(raw["requested_model"], "flash_lite");
    assert_eq!(raw["resolved_model"], "gemini-2.5-flash-lite");
    assert_eq!(raw["effective_model"], "gemini-2.5-flash-lite");

    let mut saw_late_progress = false;
    let mut final_state_model = None;
    while let Ok(evt) = rx.try_recv() {
        match evt {
            AdapterEvent::Progress { message, .. }
                if message.contains("resolved model gemini-2.5-flash-lite") =>
            { saw_late_progress = true; }
            AdapterEvent::ConversationState { run_state, model, .. } if run_state == "RUN_STATE_IDLE" => { final_state_model = model; }
            _ => {}
        }
    }
    assert!(saw_late_progress, "expected Progress with late resolved model");
    assert_eq!(final_state_model.as_deref(), Some("gemini-2.5-flash-lite"));
    server_task.await.unwrap();

    // 2. When requested model already equals its aligned tier (e.g. gemini-2.5-flash -> flash)
    //    despite High effort, CreateConversation 400 must NOT silently upgrade fallback to "pro".
    let (listener2, addr2) = bind_mock().await;
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_srv = Arc::clone(&attempts);

    let server_task2 = tokio::spawn(async move {
        let (mut sock, _) = listener2.accept().await.unwrap();
        attempts_srv.fetch_add(1, Ordering::SeqCst);
        let mut buf = vec![0u8; 8192];
        let _ = sock.read(&mut buf).await.unwrap();
        let body_str = serde_json::to_string(&json!({ "error": "flash disabled" })).unwrap();
        let http_resp = format!("HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body_str.len(), body_str);
        sock.write_all(http_resp.as_bytes()).await.unwrap();
    });

    let adapter2 = AntigravityConversationAdapter::with_endpoint(format!("http://{addr2}"), "csrf-no-upgrade", None);
    let task2 = sample_task("t-no-upgrade", vec!["crates/**"], IsolationMode::SharedLock);
    let mut ctx2 = sample_ctx(PathBuf::from("."), task2);
    ctx2.model = Some("gemini-2.5-flash".to_string());
    ctx2.effort = Some(ReasoningEffort::High);

    let (tx2, _rx2) = mpsc::channel(16);
    let err = adapter2.execute(ctx2, tx2).await.expect_err("aligned flash tier must not upgrade to pro on 400");
    assert!(err.to_string().contains("400"), "{err}");
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    server_task2.await.unwrap();
}

#[test]
fn codex_exec_and_app_server_build_resume_and_fork_commands() {
    let task = sample_task("t-codex-cont", vec!["src/**"], IsolationMode::SharedLock);
    let mut resume_ctx = sample_ctx(PathBuf::from("."), task.clone());
    resume_ctx.session_continuation = Some(SessionContinuation::Resume { session_id: "thread-prev-123".to_string() });
    let resume_args = CodexExecAdapter::build_args(&resume_ctx);
    assert_eq!(&resume_args[0..3], &["exec", "resume", "--json"]);
    assert!(resume_args.contains(&"thread-prev-123".to_string()));
    assert!(!resume_args.contains(&"--cd".to_string()));
    assert!(!resume_args.contains(&"-s".to_string()));
    assert!(!resume_args.contains(&"--skip-git-repo-check".to_string()), "inside Git repo should not force --skip-git-repo-check");
    assert_eq!(resume_args.last().map(String::as_str), Some("-"));

    let non_git_tmp = TempDirGuard::new("lokiro-codex-non-git");
    let mut non_git_ctx = resume_ctx.clone();
    non_git_ctx.working_dir = non_git_tmp.path.clone();
    assert!(CodexExecAdapter::build_args(&non_git_ctx).contains(&"--skip-git-repo-check".to_string()));

    let mut fork_ctx = sample_ctx(PathBuf::from("."), task);
    fork_ctx.session_continuation = Some(SessionContinuation::Fork { session_id: "thread-parent-9".to_string(), });
    let fork_args = CodexExecAdapter::build_args(&fork_ctx);
    assert_eq!(&fork_args[0..3], &["exec", "fork", "--json"]);
    assert!(fork_args.contains(&"thread-parent-9".to_string()));
    assert!(!fork_args.contains(&"--cd".to_string()));
    assert!(!fork_args.contains(&"-s".to_string()));
    assert_eq!(fork_args.last().map(String::as_str), Some("-"));

    let started = CodexExecAdapter::parse_jsonl_line("step-1", r#"{"type":"thread.started","thread_id":"thread-new-42"}"#);
    match started {
        Some(AdapterEvent::ConversationState { conversation_id, run_state, .. }) => {
            assert_eq!(conversation_id, "thread-new-42");
            assert_eq!(run_state, "RUN_STATE_RUNNING");
        }
        other => panic!("expected ConversationState on thread.started, got {other:?}"),
    }

    let (_, _, thread_resume_req) = CodexAppServerAdapter::build_handshake_requests(&resume_ctx);
    assert_eq!(thread_resume_req["method"], "thread/resume");
    assert_eq!(thread_resume_req["params"]["threadId"], "thread-prev-123");

    let (_, _, thread_fork_req) = CodexAppServerAdapter::build_handshake_requests(&fork_ctx);
    assert_eq!(thread_fork_req["method"], "thread/fork");
    assert_eq!(thread_fork_req["params"]["threadId"], "thread-parent-9");
}

#[tokio::test]
async fn codex_api_and_gemini_api_propagate_cache_keys_continuations_and_history() {

    static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = ENV_LOCK.lock().await;
    unsafe { std::env::set_var("OPENAI_API_KEY", "test-openai-key"); std::env::set_var("GEMINI_API_KEY", "test-gemini-key"); }

    async fn read_http_json_body(sock: &mut tokio::net::TcpStream) -> serde_json::Value {
        let mut raw = Vec::new();
        let mut chunk = [0u8; 4096];
        let header_end;
        loop {
            let n = sock.read(&mut chunk).await.unwrap();
            if n == 0 { header_end = None; break; }
            raw.extend_from_slice(&chunk[..n]);
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") { header_end = Some(pos + 4); break; }
        }
        let body_start = match header_end { Some(pos) => pos, None => return serde_json::Value::Null };
        let headers = String::from_utf8_lossy(&raw[..body_start]);
        let content_len = headers.lines().find_map(|line| {
                let (name, val) = line.split_once(':')?;
                if name.trim().eq_ignore_ascii_case("content-length") { val.trim().parse::<usize>().ok() } else { None }
            }).unwrap_or(0);
        while raw.len() < body_start + content_len {
            let n = sock.read(&mut chunk).await.unwrap();
            if n == 0 { break; }
            raw.extend_from_slice(&chunk[..n]);
        }
        serde_json::from_slice(&raw[body_start..body_start + content_len]).unwrap_or_default()
    }

    // 1. CodexApiAdapter: sends instructions, prompt_cache_key, previous_response_id; retries fresh on 404
    let (openai_listener, openai_addr) = bind_mock().await;
    let openai_bodies = Arc::new(std::sync::Mutex::new(Vec::<serde_json::Value>::new()));
    let openai_bodies_srv = Arc::clone(&openai_bodies);

    let openai_server = tokio::spawn(async move {
        for idx in 0..2 {
            let (mut sock, _) = openai_listener.accept().await.unwrap();
            let body_json = read_http_json_body(&mut sock).await;
            openai_bodies_srv.lock().unwrap().push(body_json);

            let http_resp = if idx == 0 {
                let err_body = json!({"error": {"message": "previous_response_id expired"}}).to_string();
                format!("HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", err_body.len(), err_body)
            } else {
                let sse_body = concat!(
                    "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-fresh-99\"}}\n\n", "data: {\"type\":\"response.output_text.delta\",\"delta\":\"OK \"}\n\n",
                    "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-fresh-99\",\"model\":\"gpt-5-codex\",\"usage\":{\"input_tokens\":100,\"output_tokens\":10,\"input_tokens_details\":{\"cached_tokens\":80}}}}\n\n"
                );
                format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", sse_body.len(), sse_body)
            };
            sock.write_all(http_resp.as_bytes()).await.unwrap();
        }
    });

    let codex_api = CodexApiAdapter::new().with_endpoint(format!("http://{openai_addr}/v1/responses")).with_default_model("gpt-5-codex");
    let task_oai = sample_task("t-oai", vec!["src/**"], IsolationMode::SharedLock);
    let mut ctx_oai = sample_ctx(PathBuf::from("."), task_oai);
    ctx_oai.system_prompt = Some("Stable master & parent prefix".to_string());
    ctx_oai.prompt = "Delta task prompt".to_string();
    ctx_oai.metadata = json!({ "fallback_full_prompt": "Stable master & parent prefix\n\nFull delta task prompt" });
    ctx_oai.cache_key = Some("lokiro:run-1:parent-1".to_string());
    ctx_oai.session_continuation = Some(SessionContinuation::Resume { session_id: "resp-stale-1".to_string(), });
    let (tx_oai, _rx_oai) = mpsc::channel(32);
    let oai_out = codex_api.execute(ctx_oai, tx_oai).await.unwrap();
    openai_server.await.unwrap();
    assert_eq!(oai_out.summary, "OK ");
    assert_eq!(oai_out.raw_output.unwrap()["conversation_id"], json!("resp-fresh-99"));
    {
        let recorded_oai = openai_bodies.lock().unwrap();
        assert_eq!(recorded_oai.len(), 2);
        assert_eq!(recorded_oai[0]["instructions"], "Stable master & parent prefix");
        assert_eq!(recorded_oai[0]["input"], "Delta task prompt");
        assert_eq!(recorded_oai[0]["prompt_cache_key"], "lokiro:run-1:parent-1");
        assert_eq!(recorded_oai[0]["previous_response_id"], "resp-stale-1");
        assert_eq!(recorded_oai[1]["instructions"], "Stable master & parent prefix");
        assert_eq!(recorded_oai[1]["input"], "Full delta task prompt");
        assert!(recorded_oai[1].get("previous_response_id").is_none());
    }

    // 2. GeminiApiAdapter: sends systemInstruction + multi-turn contents from conversation_history
    let (gem_listener, gem_addr) = bind_mock().await;
    let gem_body_cap = Arc::new(std::sync::Mutex::new(None::<serde_json::Value>));
    let gem_body_srv = Arc::clone(&gem_body_cap);

    let gem_server = tokio::spawn(async move {
        let (mut sock, _) = gem_listener.accept().await.unwrap();
        let body_json = read_http_json_body(&mut sock).await;
        *gem_body_srv.lock().unwrap() = Some(body_json);

        let resp_body = json!({ "candidates": [{"content": {"parts": [{"text": "Gemini done"}]}}], "usageMetadata": { "promptTokenCount": 50, "cachedContentTokenCount": 30, "candidatesTokenCount": 12 } }).to_string();
        let http_resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", resp_body.len(), resp_body);
        sock.write_all(http_resp.as_bytes()).await.unwrap();
    });

    let gemini_api = GeminiApiAdapter::new().with_base_url(format!("http://{gem_addr}/v1beta")).with_default_model("gemini-2.5-flash");
    let task_gem = sample_task("t-gem", vec!["src/**"], IsolationMode::SharedLock);
    let mut ctx_gem = sample_ctx(PathBuf::from("."), task_gem);
    ctx_gem.system_prompt = Some("Stable Gemini prefix".to_string());
    ctx_gem.conversation_history = vec![ConversationTurn { role: "user".to_string(), text: "Sibling 1 task".to_string() }, ConversationTurn { role: "model".to_string(), text: "Sibling 1 done".to_string() }];
    ctx_gem.prompt = "Sibling 2 task".to_string();
    let (tx_gem, _rx_gem) = mpsc::channel(16);
    let gem_out = gemini_api.execute(ctx_gem, tx_gem).await.unwrap();
    gem_server.await.unwrap();
    assert_eq!(gem_out.summary, "Gemini done");
    let recorded_gem = gem_body_cap.lock().unwrap().clone().unwrap();
    assert_eq!(recorded_gem["systemInstruction"]["parts"][0]["text"], "Stable Gemini prefix");
    let contents = recorded_gem["contents"].as_array().unwrap();
    assert_eq!(contents.len(), 3);
    assert_eq!(contents[0]["role"], "user");
    assert_eq!(contents[0]["parts"][0]["text"], "Sibling 1 task");
    assert_eq!(contents[1]["role"], "model");
    assert_eq!(contents[1]["parts"][0]["text"], "Sibling 1 done");
    assert_eq!(contents[2]["role"], "user");
    assert_eq!(contents[2]["parts"][0]["text"], "Sibling 2 task");
}

#[tokio::test]
async fn antigravity_attach_and_wait_handles_idle_and_running_conversations() {

    let (listener, addr) = bind_mock().await;
    let running_polls = Arc::new(AtomicUsize::new(0));
    let running_polls_srv = Arc::clone(&running_polls);

    let srv = tokio::spawn(async move {
        for _ in 0..4 {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            let header_end;
            loop {
                let n = sock.read(&mut chunk).await.unwrap();
                if n == 0 { header_end = None; break; }
                raw.extend_from_slice(&chunk[..n]);
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") { header_end = Some(pos + 4); break; }
            }
            let body_start = header_end.unwrap();
            let headers = String::from_utf8_lossy(&raw[..body_start]);
            let content_len = headers.lines().find_map(|line| {
                    let (name, val) = line.split_once(':')?;
                    if name.trim().eq_ignore_ascii_case("content-length") { val.trim().parse::<usize>().ok() } else { None }
                }).unwrap_or(0);
            while raw.len() < body_start + content_len {
                let n = sock.read(&mut chunk).await.unwrap();
                if n == 0 { break; }
                raw.extend_from_slice(&chunk[..n]);
            }
            let body: serde_json::Value = serde_json::from_slice(&raw[body_start..body_start + content_len]).unwrap_or_default();
            let cid = body["conversationId"].as_str().unwrap_or("");
            let resp_json = if cid == "conv-idle" {
                json!({ "conversation": { "id": "conv-idle", "state": { "runState": "RUN_STATE_IDLE", "summary": "Done while offline", "model": "gemini-3.5-pro" } } })
            } else {
                let n = running_polls_srv.fetch_add(1, Ordering::SeqCst);
                if n < 2 {
                    json!({ "conversation": { "id": "conv-running", "state": { "runState": "RUN_STATE_RUNNING", "model": "gemini-3.5-pro" } } })
                } else { json!({ "conversation": { "id": "conv-running", "state": { "runState": "RUN_STATE_IDLE", "summary": "Finished after reattach", "model": "gemini-3.5-pro" } } }) }
            };
            let body_str = resp_json.to_string();
            let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body_str.len(), body_str);
            sock.write_all(resp.as_bytes()).await.unwrap();
        }
    });

    let adapter = AntigravityConversationAdapter::with_endpoint(format!("http://{addr}"), "tok-1", None).with_poll_interval(Duration::from_millis(15));

    // 1. Already RUN_STATE_IDLE conversation finishes cleanly without waiting.
    let (tx1, mut rx1) = mpsc::channel(16);
    let out1 = adapter.attach_and_wait("step-1".to_string(), "task-1".to_string(), "conv-idle".to_string(), None, tx1).await.unwrap();
    assert_eq!(out1.summary, "Done while offline");
    assert_eq!(out1.raw_output.unwrap()["effective_model"], json!("gemini-3.5-pro"));
    let mut evs1 = Vec::new();
    while let Ok(ev) = rx1.try_recv() { evs1.push(ev); }
    assert!(evs1.iter().any(|e| matches!(e, AdapterEvent::ConversationState { run_state, .. } if run_state == "RUN_STATE_IDLE")));

    // 2. Active RUN_STATE_RUNNING conversation polls until RUN_STATE_IDLE.
    let (tx2, mut rx2) = mpsc::channel(32);
    let out2 = adapter.attach_and_wait("step-2".to_string(), "task-2".to_string(), "conv-running".to_string(), None, tx2).await.unwrap();
    assert_eq!(out2.summary, "Finished after reattach");
    assert_eq!(running_polls.load(Ordering::SeqCst), 3);
    let mut saw_running = false;
    let mut saw_idle = false;
    while let Ok(ev) = rx2.try_recv() {
        if let AdapterEvent::ConversationState { run_state, .. } = ev {
            if run_state == "RUN_STATE_RUNNING" { saw_running = true; } else if run_state == "RUN_STATE_IDLE" { saw_idle = true; }
        }
    }
    assert!(saw_running && saw_idle);

    srv.await.unwrap();
}

#[tokio::test]
async fn antigravity_default_uses_orchestrator_neon_and_falls_back_through_neon_high() {

    // Non-preset orchestrator IDs must NOT be downgraded to "pro"
    let custom_orch = AntigravityConversationAdapter::resolve_model_with_effort(Some("gemini-pro-orchestrator-custom"), None);
    assert_eq!(custom_orch.request_model, "gemini-pro-orchestrator-custom");
    assert_eq!(custom_orch.fallback_tier, AntigravityModelTier::Pro);

    let (listener, addr) = bind_mock().await;
    let attempted_models = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let attempted_srv = Arc::clone(&attempted_models);

    let srv = tokio::spawn(async move {
        // Expect 3 requests:
        // 1. CreateConversation with default "gemini-pro-orchestrator-neon" -> 400
        // 2. CreateConversation fallback to "gemini-4-neon-high" -> 200
        // 3. GetConversation -> RUN_STATE_IDLE
        for req_idx in 0..3 {
            let (mut sock, req_text, _, body_json) = next_req(&listener).await;

            let (status_line, resp_body) = if req_text.contains("CreateConversation") {
                let model = body_json["model"].as_str().unwrap_or("").to_string();
                attempted_srv.lock().unwrap().push(model.clone());
                if req_idx == 0 {
                    assert_eq!(model, "gemini-pro-orchestrator-neon");
                    ("HTTP/1.1 400 Bad Request", json!({ "code": "invalid_argument", "message": "orchestrator unavailable" }))
                } else {
                    assert_eq!(model, "gemini-4-neon-high");
                    ("HTTP/1.1 200 OK", json!({ "conversation": { "id": "conv-neon-fb", "state": { "runState": "RUN_STATE_RUNNING", "updateTime": "2026-11-30T00:00:00Z", "summary": "" } } }))
                }
            } else { ("HTTP/1.1 200 OK", json!({ "conversation": { "id": "conv-neon-fb", "state": { "runState": "RUN_STATE_IDLE", "updateTime": "2026-11-30T00:00:05Z", "summary": "Completed on gemini-4-neon-high" } } })) };

            let body_str = serde_json::to_string(&resp_body).unwrap();
            let http_resp = format!("{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body_str.len(), body_str);
            sock.write_all(http_resp.as_bytes()).await.unwrap();
        }
    });

    let adapter = AntigravityConversationAdapter::with_endpoint(
        format!("http://{addr}"), "csrf-neon-fb", None,
    ).with_poll_interval(Duration::from_millis(15));

    let task = sample_task("t-default-neon", vec!["src/**"], IsolationMode::SharedLock);
    let mut ctx = sample_ctx(PathBuf::from("."), task);
    ctx.model = None;
    ctx.effort = None;

    let (tx, _rx) = mpsc::channel(32);
    let outcome = adapter.execute(ctx, tx).await.expect("execute with neon fallback");
    assert_eq!(outcome.summary, "Completed on gemini-4-neon-high");
    let raw = outcome.raw_output.unwrap();
    assert_eq!(raw["requested_model"], "gemini-pro-orchestrator-neon");
    assert_eq!(raw["effective_model"], "gemini-4-neon-high");
    assert_eq!(raw["fallback_used"], true);
    assert_eq!(*attempted_models.lock().unwrap(), vec!["gemini-pro-orchestrator-neon".to_string(), "gemini-4-neon-high".to_string()]);

    srv.await.unwrap();
}

#[test]
fn antigravity_namespace_stripping_legacy_thinking_and_placeholder_aliases() {
    // Non-preset concrete models must strip namespace prefixes and infer effort from suffix
    let neon_low = AntigravityConversationAdapter::resolve_model_with_effort(Some("antigravity/gemini-4-neon-low"), None);
    assert_eq!(neon_low.request_model, "gemini-4-neon-low");
    assert_eq!(neon_low.fallback_tier, AntigravityModelTier::Pro);
    assert_eq!(neon_low.effective_effort, ReasoningEffort::Low);

    let carbon_med = AntigravityConversationAdapter::resolve_model_with_effort(Some("models/gemini-4-carbon-medium"), None);
    assert_eq!(carbon_med.request_model, "gemini-4-carbon-medium");
    assert_eq!(carbon_med.fallback_tier, AntigravityModelTier::Pro);
    assert_eq!(carbon_med.effective_effort, ReasoningEffort::Medium);

    // gemini-2.5-flash-thinking maps to flash tier instead of leaking to Antigravity's Gemini 3.5 Flash Lite
    let flash_thinking = AntigravityConversationAdapter::resolve_model_with_effort(Some("gemini-2.5-flash-thinking"), None);
    assert_eq!(flash_thinking.request_model, "flash");
    assert_eq!(flash_thinking.fallback_tier, AntigravityModelTier::Flash);

    // Placeholder & human aliases resolve directly to Orchestrator Neon / Neon High
    for alias in ["MODEL_PLACEHOLDER_M537", "Orchestrator Gemini 4 Neon (High)", "orchestrator_neon"] {
        let res = AntigravityConversationAdapter::resolve_model_with_effort(Some(alias), None);
        assert_eq!(res.request_model, "gemini-pro-orchestrator-neon", "alias={alias}");
    }
    let m532 = AntigravityConversationAdapter::resolve_model_with_effort(Some("MODEL_PLACEHOLDER_M532"), None);
    assert_eq!(m532.request_model, "gemini-4-neon-high");
}

#[tokio::test]
async fn antigravity_transcript_actual_model_detects_substitution_including_large_tail() {

    let tmp_brain = std::env::temp_dir().join(format!("lokiro-agy-brain-test-{}", uuid::Uuid::new_v4()));
    let conv_id = "conv-transcript-detect";
    let logs_dir = tmp_brain.join(conv_id).join(".system_generated").join("logs");
    std::fs::create_dir_all(&logs_dir).unwrap();
    let transcript_path = logs_dir.join("transcript.jsonl");

    // Write > 80 KiB of padding entries followed by a real model turn in the tail.
    let mut initial_content = String::new();
    let pad_line = format!("{{\"step_index\":0,\"type\":\"USER_INPUT\",\"content\":\"{}\"}}\n", "x".repeat(2048));
    for _ in 0..45 { initial_content.push_str(&pad_line); }
    initial_content.push_str("{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"model\":\"gemini-4-neon-high\",\"input_tokens\":100,\"output_tokens\":20}\n");
    std::fs::write(&transcript_path, &initial_content).unwrap();

    let (listener, addr) = bind_mock().await;
    let transcript_for_srv = transcript_path.clone();

    let srv = tokio::spawn(async move {
        // 1. CreateConversation (omits model field, matching real Antigravity LS)
        // 2. GetConversation poll 1 -> RUN_STATE_RUNNING (still omits model; transcript has gemini-4-neon-high)
        // 3. GetConversation poll 2 -> RUN_STATE_IDLE (after transcript appends gemini-pro-orchestrator-neon)
        for req_idx in 0..3 {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let _ = sock.read(&mut buf).await.unwrap();
            let resp_body = match req_idx {
                0 => json!({ "conversation": { "id": conv_id, "state": { "runState": "RUN_STATE_RUNNING", "updateTime": "2026-11-30T10:00:00Z", "summary": "" } } }),
                1 => {
                    // After poll 1, append a new turn to verify fingerprint change picks up latest model.
                    let mut updated = std::fs::read_to_string(&transcript_for_srv).unwrap();
                    updated.push_str("{\"step_index\":2,\"type\":\"PLANNER_RESPONSE\",\"model\":\"gemini-pro-orchestrator-neon\",\"input_tokens\":200,\"output_tokens\":40}\n");
                    std::fs::write(&transcript_for_srv, updated).unwrap();
                    json!({ "conversation": { "id": conv_id, "state": { "runState": "RUN_STATE_RUNNING", "updateTime": "2026-11-30T10:00:02Z", "summary": "Working..." } } })
                }
                _ => json!({ "conversation": { "id": conv_id, "state": { "runState": "RUN_STATE_IDLE", "updateTime": "2026-11-30T10:00:05Z", "summary": "Done" } } }),
            };
            write_http_json(&mut sock, "200 OK", &resp_body).await;
        }
    });

    let adapter = AntigravityConversationAdapter::with_endpoint(
        format!("http://{addr}"), "csrf-transcript", None,
    ).with_poll_interval(Duration::from_millis(20)).with_brain_dir(&tmp_brain);

    let task = sample_task("t-transcript", vec!["src/**"], IsolationMode::SharedLock);
    let mut ctx = sample_ctx(PathBuf::from("."), task);
    ctx.model = Some("pro".to_string());

    let (tx, mut rx) = mpsc::channel(32);
    let outcome = adapter.execute(ctx, tx).await.unwrap();
    let raw = outcome.raw_output.unwrap();
    assert_eq!(raw["requested_model"], "pro");
    assert_eq!(raw["resolved_model"], "gemini-pro-orchestrator-neon");
    assert_eq!(raw["effective_model"], "gemini-pro-orchestrator-neon");

    let mut saw_resolved_progress = false;
    while let Ok(ev) = rx.try_recv() {
        if let AdapterEvent::Progress { message, .. } = ev
            && message.contains("resolved model gemini-pro-orchestrator-neon")
        { saw_resolved_progress = true; }
    }
    assert!(saw_resolved_progress, "expected progress event when transcript model changed");

    srv.await.unwrap();
    let _ = std::fs::remove_dir_all(&tmp_brain);
}

#[tokio::test]
async fn detailed_worktree_merge_detects_conflict_keeps_repo_clean_and_resolves_in_worktree() {
    use lokiro_runtime::MergeWorktreeOutcome;

    let temp = TempDirGuard::new("wt-conflict-primitives");
    let repo_root = temp.path.join("repo");
    std::fs::create_dir_all(&repo_root).unwrap();

    let run_git = |cwd: &PathBuf, args: &[&str]| {
        let out = std::process::Command::new(resolve_git_binary()).args(args).current_dir(cwd).output().expect("git command");
        assert!(out.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
    };
    run_git(&repo_root, &["init", "-b", "main"]);
    run_git(&repo_root, &["config", "user.email", "test@lokiro.local"]);
    run_git(&repo_root, &["config", "user.name", "Lokiro Tester"]);
    std::fs::write(repo_root.join("shared.txt"), "base line\n").unwrap();
    run_git(&repo_root, &["add", "-A"]);
    run_git(&repo_root, &["commit", "-m", "init"]);

    let mgr = WorktreeManager::new();
    let wt_a = mgr.create_worktree(&repo_root, "run-c", "task-a", Some("main")).await.unwrap();
    let wt_b = mgr.create_worktree(&repo_root, "run-c", "task-b", Some("main")).await.unwrap();

    std::fs::write(wt_a.worktree_path.join("shared.txt"), "base line\nchange from A\n").unwrap();
    let sha_a = mgr.commit_worktree_changes(&wt_a.worktree_path, "feat: A change").await.unwrap().unwrap();

    std::fs::write(wt_b.worktree_path.join("shared.txt"), "base line\nchange from B\n").unwrap();
    let _sha_b = mgr.commit_worktree_changes(&wt_b.worktree_path, "feat: B change").await.unwrap().unwrap();

    let outcome_a = mgr.merge_worktree_to_base_detailed(&repo_root, &wt_a.branch, "main").await.unwrap();
    match outcome_a {
        MergeWorktreeOutcome::Merged { merged_files, .. } => { assert!(merged_files.contains(&"shared.txt".to_string())); }
        MergeWorktreeOutcome::Conflict(_) => panic!("expected clean merge for A"),
    }

    let outcome_b = mgr.merge_worktree_to_base_detailed(&repo_root, &wt_b.branch, "main").await.unwrap();
    let details = match outcome_b { MergeWorktreeOutcome::Conflict(d) => d, MergeWorktreeOutcome::Merged { .. } => panic!("expected merge conflict for B") };
    assert_eq!(details.conflicted_files.len(), 1);
    assert_eq!(details.conflicted_files[0].path, "shared.txt");
    assert!(details.conflicted_files[0].conflict_excerpt.contains("<<<<<<<"));
    assert!(details.conflicted_files[0].target_commits.iter().any(|c| c == &sha_a), "expected target_commits to include A's commit {sha_a}, got {:?}", details.conflicted_files[0].target_commits);
    // Repo root must remain completely clean after conflict abort
    assert!(mgr.list_dirty_paths(&repo_root).await.is_empty());

    // Prepare isolated conflict resolution inside wt_b
    let unmerged = mgr.prepare_conflict_resolution_worktree(&wt_b.worktree_path, "main").await.unwrap();
    assert_eq!(unmerged, vec!["shared.txt".to_string()]);

    let remaining_before = mgr.find_remaining_conflict_markers(&wt_b.worktree_path, &unmerged).await.unwrap();
    assert_eq!(remaining_before, vec!["shared.txt".to_string()]);

    std::fs::write(wt_b.worktree_path.join("shared.txt"), "base line\nchange from A\nchange from B\n").unwrap();
    let remaining_after = mgr.find_remaining_conflict_markers(&wt_b.worktree_path, &unmerged).await.unwrap();
    assert!(remaining_after.is_empty());

    let diff_for_signoff = mgr.capture_conflict_resolution_diff(&wt_b.worktree_path, "main", &unmerged).await.unwrap();
    assert!(diff_for_signoff.contains("+change from B"));

    let res_sha = mgr.commit_conflict_resolution(&wt_b.worktree_path, "merge: resolve conflict with A").await.unwrap();
    assert!(!res_sha.is_empty());

    match mgr.merge_worktree_to_base_detailed(&repo_root, &wt_b.branch, "main").await.unwrap()
    {
        MergeWorktreeOutcome::Merged { merged_files, .. } => { assert!(merged_files.contains(&"shared.txt".to_string())); }
        MergeWorktreeOutcome::Conflict(d) => panic!("expected clean merge after resolution: {d:?}"),
    }

    let final_content = std::fs::read_to_string(repo_root.join("shared.txt")).unwrap();
    assert!(final_content.contains("change from A"));
    assert!(final_content.contains("change from B"));
    assert!(!final_content.contains("<<<<<<<"));
}

#[tokio::test]
async fn large_file_tail_conflict_excerpt_and_streaming_marker_detection() {
    use lokiro_runtime::MergeWorktreeOutcome;

    let temp = TempDirGuard::new("wt-large-tail-conflict");
    let repo_root = temp.path.join("repo");
    std::fs::create_dir_all(&repo_root).unwrap();

    run_git_cmd(&repo_root, &["init", "-b", "main"]).await;
    run_git_cmd(&repo_root, &["config", "user.email", "test@lokiro.local"]).await;
    run_git_cmd(&repo_root, &["config", "user.name", "Lokiro Tester"]).await;

    // Build a > 90 KiB file so the conflict at the tail lies well past the 8 KiB excerpt limit.
    let mut base_body = String::new();
    for idx in 1..=1200 {
        base_body.push_str(&format!("line-{idx:04}: padding content for large file streaming conflict scan verification 0123456789\n"));
    }
    let mut base_file = base_body.clone();
    base_file.push_str("tail-anchor-before\ntail-conflict-target = base\ntail-anchor-after\n");
    std::fs::write(repo_root.join("large.txt"), &base_file).unwrap();
    run_git_cmd(&repo_root, &["add", "-A"]).await;
    run_git_cmd(&repo_root, &["commit", "-m", "init large file"]).await;

    let mgr = WorktreeManager::new();
    let wt_a = mgr.create_worktree(&repo_root, "run-tail", "task-a", Some("main")).await.unwrap();
    let wt_b = mgr.create_worktree(&repo_root, "run-tail", "task-b", Some("main")).await.unwrap();

    let mut content_a = base_body.clone();
    content_a.push_str("tail-anchor-before\ntail-conflict-target = value_from_A\ntail-anchor-after\n");
    std::fs::write(wt_a.worktree_path.join("large.txt"), &content_a).unwrap();
    mgr.commit_worktree_changes(&wt_a.worktree_path, "feat: A tail edit").await.unwrap();

    let mut content_b = base_body.clone();
    content_b.push_str("tail-anchor-before\ntail-conflict-target = value_from_B\ntail-anchor-after\n");
    std::fs::write(wt_b.worktree_path.join("large.txt"), &content_b).unwrap();
    mgr.commit_worktree_changes(&wt_b.worktree_path, "feat: B tail edit").await.unwrap();

    assert!(matches!(mgr.merge_worktree_to_base_detailed(&repo_root, &wt_a.branch, "main").await.unwrap(), MergeWorktreeOutcome::Merged { .. }));

    let details = match mgr.merge_worktree_to_base_detailed(&repo_root, &wt_b.branch, "main").await.unwrap()
    { MergeWorktreeOutcome::Conflict(d) => d, MergeWorktreeOutcome::Merged { .. } => panic!("expected tail conflict") };

    assert_eq!(details.conflicted_files.len(), 1);
    let excerpt = &details.conflicted_files[0].conflict_excerpt;
    assert!(excerpt.len() <= 8 * 1024, "excerpt exceeded 8 KiB: {} bytes", excerpt.len());
    assert!(excerpt.contains("<<<<<<<"), "excerpt missing start marker: {excerpt}");
    assert!(excerpt.contains("======="), "excerpt missing mid marker: {excerpt}");
    assert!(excerpt.contains(">>>>>>>"), "excerpt missing end marker: {excerpt}");
    assert!(excerpt.contains("value_from_A"), "excerpt missing A side: {excerpt}");
    assert!(excerpt.contains("value_from_B"), "excerpt missing B side: {excerpt}");
    assert!(excerpt.contains("1201: tail-anchor-before"), "excerpt missing line-numbered context: {excerpt}");
    assert!(!excerpt.starts_with("1: line-0001"), "excerpt should extract conflict block rather than file head");

    // Abort when no merge is active should cleanly be a no-op.
    mgr.abort_worktree_merge(&wt_b.worktree_path).await.unwrap();

    // Prepare isolated merge in wt_b and verify streaming marker detection.
    let unmerged = mgr.prepare_conflict_resolution_worktree(&wt_b.worktree_path, "main").await.unwrap();
    assert_eq!(unmerged, vec!["large.txt".to_string()]);

    let remaining = mgr.find_remaining_conflict_markers(&wt_b.worktree_path, &unmerged).await.unwrap();
    assert_eq!(remaining, vec!["large.txt".to_string()]);

    let mut resolved = base_body;
    resolved.push_str("tail-anchor-before\ntail-conflict-target = combined_A_B\ntail-anchor-after\n");
    std::fs::write(wt_b.worktree_path.join("large.txt"), &resolved).unwrap();

    let remaining_after = mgr.find_remaining_conflict_markers(&wt_b.worktree_path, &unmerged).await.unwrap();
    assert!(remaining_after.is_empty());

    // Abort an actual in-progress merge cleanly restores worktree state.
    mgr.abort_worktree_merge(&wt_b.worktree_path).await.unwrap();
    assert!(mgr.list_dirty_paths(&repo_root).await.is_empty());
}

#[tokio::test]
async fn multi_file_conflict_batched_target_commits_mapping() {
    use lokiro_runtime::MergeWorktreeOutcome;

    let temp = TempDirGuard::new("wt-batch-commits");
    let repo_root = temp.path.join("repo");
    std::fs::create_dir_all(&repo_root).unwrap();

    run_git_cmd(&repo_root, &["init", "-b", "main"]).await;
    run_git_cmd(&repo_root, &["config", "user.email", "test@lokiro.local"]).await;
    run_git_cmd(&repo_root, &["config", "user.name", "Lokiro Tester"]).await;

    std::fs::write(repo_root.join("alpha.txt"), "alpha base\n").unwrap();
    std::fs::write(repo_root.join("beta.txt"), "beta base\n").unwrap();
    std::fs::write(repo_root.join("gamma.txt"), "gamma base\n").unwrap();
    run_git_cmd(&repo_root, &["add", "-A"]).await;
    run_git_cmd(&repo_root, &["commit", "-m", "init three files"]).await;

    let mgr = WorktreeManager::new();
    let wt_a = mgr.create_worktree(&repo_root, "run-batch", "task-a", Some("main")).await.unwrap();
    let wt_b = mgr.create_worktree(&repo_root, "run-batch", "task-b", Some("main")).await.unwrap();

    // Task A edits alpha.txt and beta.txt, merges into main.
    std::fs::write(wt_a.worktree_path.join("alpha.txt"), "alpha from A\n").unwrap();
    std::fs::write(wt_a.worktree_path.join("beta.txt"), "beta from A\n").unwrap();
    let sha_a = mgr.commit_worktree_changes(&wt_a.worktree_path, "feat: A edits alpha and beta").await.unwrap().unwrap();
    assert!(matches!(mgr.merge_worktree_to_base_detailed(&repo_root, &wt_a.branch, "main").await.unwrap(), MergeWorktreeOutcome::Merged { .. }));

    // Task C branches from updated main, edits beta.txt and gamma.txt, merges into main.
    let wt_c = mgr.create_worktree(&repo_root, "run-batch", "task-c", Some("main")).await.unwrap();
    std::fs::write(wt_c.worktree_path.join("beta.txt"), "beta from C\n").unwrap();
    std::fs::write(wt_c.worktree_path.join("gamma.txt"), "gamma from C\n").unwrap();
    let sha_c = mgr.commit_worktree_changes(&wt_c.worktree_path, "feat: C edits beta and gamma").await.unwrap().unwrap();
    assert!(matches!(mgr.merge_worktree_to_base_detailed(&repo_root, &wt_c.branch, "main").await.unwrap(), MergeWorktreeOutcome::Merged { .. }));

    // Task B (branched from initial main) edits all three files conflictingly.
    std::fs::write(wt_b.worktree_path.join("alpha.txt"), "alpha from B\n").unwrap();
    std::fs::write(wt_b.worktree_path.join("beta.txt"), "beta from B\n").unwrap();
    std::fs::write(wt_b.worktree_path.join("gamma.txt"), "gamma from B\n").unwrap();
    mgr.commit_worktree_changes(&wt_b.worktree_path, "feat: B edits all three").await.unwrap();

    let details = match mgr.merge_worktree_to_base_detailed(&repo_root, &wt_b.branch, "main").await.unwrap()
    { MergeWorktreeOutcome::Conflict(d) => d, MergeWorktreeOutcome::Merged { .. } => panic!("expected multi-file conflict") };

    assert_eq!(details.conflicted_files.len(), 3);
    let by_path: std::collections::HashMap<&str, &Vec<String>> = details.conflicted_files.iter().map(|f| (f.path.as_str(), &f.target_commits)).collect();

    assert!(by_path["alpha.txt"].contains(&sha_a));
    assert!(!by_path["alpha.txt"].contains(&sha_c));
    assert!(by_path["beta.txt"].contains(&sha_a));
    assert!(by_path["beta.txt"].contains(&sha_c));
    assert!(by_path["gamma.txt"].contains(&sha_c));
    assert!(!by_path["gamma.txt"].contains(&sha_a));
}

#[tokio::test]
async fn bounded_streaming_diff_and_untracked_file_truncation() {
    let temp = TempDirGuard::new("wt-bounded-stream");
    let repo_root = temp.path.join("repo");
    std::fs::create_dir_all(&repo_root).unwrap();

    run_git_cmd(&repo_root, &["init", "-b", "main"]).await;
    run_git_cmd(&repo_root, &["config", "user.email", "test@lokiro.local"]).await;
    run_git_cmd(&repo_root, &["config", "user.name", "Lokiro Tester"]).await;

    std::fs::write(repo_root.join("big.txt"), "initial\n").unwrap();
    run_git_cmd(&repo_root, &["add", "-A"]).await;
    run_git_cmd(&repo_root, &["commit", "-m", "init"]).await;

    let max_bytes = 256;
    let mgr = WorktreeManager::with_max_patch_bytes(max_bytes);
    let wt = mgr.create_worktree(&repo_root, "run-bound", "task-1", Some("main")).await.unwrap();

    // 1. Huge untracked UTF-8 file (with multi-byte Chinese characters across byte boundaries).
    let huge_utf8 = "中文测试内容-streaming-bounded-untracked-line\n".repeat(4000);
    std::fs::write(wt.worktree_path.join("huge_untracked.txt"), &huge_utf8).unwrap();

    let untracked_diff = mgr.capture_diff_summary(&wt.worktree_path).await.unwrap();
    assert!(untracked_diff.truncated);
    assert!(untracked_diff.patch.len() <= max_bytes);
    assert!(untracked_diff.patch.ends_with("... [truncated]"));
    assert!(!untracked_diff.patch.contains("Binary file"), "bounded UTF-8 read should not misclassify valid UTF-8 text as binary: {}", untracked_diff.patch);
    assert!(untracked_diff .changed_files.contains(&"huge_untracked.txt".to_string()));

    // 2. Huge tracked diff output exceeding max_patch_bytes (streaming git diff termination).
    let huge_tracked = "tracked-diff-streaming-line-0123456789abcdef\n".repeat(4000);
    std::fs::write(wt.worktree_path.join("big.txt"), &huge_tracked).unwrap();

    let tracked_diff = mgr.capture_diff_summary(&wt.worktree_path).await.unwrap();
    assert!(tracked_diff.truncated);
    assert!(tracked_diff.patch.len() <= max_bytes);
    assert!(tracked_diff.patch.ends_with("... [truncated]"));

    // 3. capture_conflict_resolution_diff also enforces streaming byte cap.
    let res_diff = mgr.capture_conflict_resolution_diff(&wt.worktree_path, "main", &["big.txt".to_string()]).await.unwrap();
    assert!(res_diff.len() <= max_bytes);
    assert!(res_diff.ends_with("... [truncated]"));
}

#[test]
fn lease_overlap_and_coverage_rolling_dp_regression() {
    // Rootless wildcard overlap and disjoint suffixes/prefixes
    assert!(LeaseEvaluator::patterns_overlap("*.rs", "crates/a/src/lib.rs").unwrap());
    assert!(!LeaseEvaluator::patterns_overlap("*.rs", "crates/a/src/lib.ts").unwrap());
    assert!(LeaseEvaluator::patterns_overlap("*README*", "docs/README.md").unwrap());
    assert!(LeaseEvaluator::patterns_overlap("README*", "README/notes.md").unwrap());
    assert!(!LeaseEvaluator::patterns_overlap("README*", "docs/README.md").unwrap());

    // Cross-segment single-star wildcards vs disjoint prefixes/suffixes
    assert!(LeaseEvaluator::patterns_overlap("src/*.rs", "src/nested/main.rs").unwrap());
    assert!(!LeaseEvaluator::patterns_overlap("src/*.rs", "src/nested/main.ts").unwrap());
    assert!(!LeaseEvaluator::patterns_overlap("crates/lokiro-core/**", "crates/lokiro-runtime/**").unwrap());
    assert!(!LeaseEvaluator::patterns_overlap("src/**/foo.rs", "src/**/bar.rs").unwrap());

    // Multi-globstar and segment wildcard DP edge cases
    assert!(LeaseEvaluator::patterns_overlap("a/**/**/b.rs", "a/b.rs").unwrap());
    assert!(LeaseEvaluator::patterns_overlap("a/**/x/*/z.rs", "a/b/c/x/y/z.rs").unwrap());
    assert!(LeaseEvaluator::patterns_overlap("src/foo*bar*baz.rs", "src/foo_1_bar_2_baz.rs").unwrap());
    assert!(LeaseEvaluator::patterns_overlap("src/foo?bar.rs", "src/fooxbar.rs").unwrap());
    assert!(!LeaseEvaluator::patterns_overlap("src/foo?bar.rs", "src/fooxxbar.rs").unwrap());
    assert!(LeaseEvaluator::patterns_overlap("src/*a.rs", "src/b*.rs").unwrap());
    assert!(!LeaseEvaluator::patterns_overlap("src/a*b.rs", "src/c*d.rs").unwrap());
    assert!(LeaseEvaluator::patterns_overlap("src/{a,b}/[0-9]*.rs", "src/b/3_mod.rs").unwrap());
    assert!(!LeaseEvaluator::patterns_overlap("src/{a,b}/*.rs", "src/c/mod.rs").unwrap());

    // Coverage regression checks
    assert!(LeaseEvaluator::is_pattern_covered("a/b/c/d.rs", &["a/**/**/d.rs".into()]).unwrap());
    assert!(LeaseEvaluator::is_pattern_covered("a/d.rs", &["a/**/**/d.rs".into()]).unwrap());
    assert!(LeaseEvaluator::is_pattern_covered("src/api/v1/**", &["src/**".into()]).unwrap());
    assert!(!LeaseEvaluator::is_pattern_covered("src/**", &["src/api/**".into()]).unwrap());
    assert!(LeaseEvaluator::is_pattern_covered("src/foo_bar.rs", &["src/foo*.rs".into()]).unwrap());
    assert!(!LeaseEvaluator::is_pattern_covered("src/baz_bar.rs", &["src/foo*.rs".into()]).unwrap());
}

#[test]
fn prompt_cache_key_normalization_codex_prefix_pinning_and_antigravity_cache_stable_presets() {
    // 1. normalize_prompt_cache_key preserves <=64 ASCII keys and deterministically hashes >64 keys
    let short_key = "lokiro:44b13fa6:abcdef0123456789";
    assert_eq!(normalize_prompt_cache_key(short_key), short_key);

    let long_key_a = "lokiro:44b13fa6-6df1-46a7-8768-0955d21c8f7d:3766635d-dcb9-4635-a2e4-66500e2d0cfb";
    assert_eq!(long_key_a.len(), 80);
    let norm_a1 = CodexApiAdapter::normalize_prompt_cache_key(long_key_a);
    let norm_a2 = CodexApiAdapter::normalize_prompt_cache_key(long_key_a);
    assert_eq!(norm_a1, norm_a2, "normalization must be deterministic");
    assert!(norm_a1.len() <= MAX_PROMPT_CACHE_KEY_LEN, "normalized key exceeds 64 chars: {norm_a1}");

    let long_key_b = "lokiro:44b13fa6-6df1-46a7-8768-0955d21c8f7d:00000000-dcb9-4635-a2e4-66500e2d0cfb";
    let norm_b = CodexApiAdapter::normalize_prompt_cache_key(long_key_b);
    assert!(norm_b.len() <= MAX_PROMPT_CACHE_KEY_LEN);
    assert_ne!(norm_a1, norm_b, "distinct 80-char keys must not collide");

    // 2. CodexAppServerAdapter injects developerInstructions ONLY on thread/start
    let task = sample_task("t-prefix", vec!["crates/lokiro-runtime/**"], IsolationMode::GitWorktree);
    let mut fresh_ctx = sample_ctx(PathBuf::from("."), task.clone());
    fresh_ctx.system_prompt = Some("Stable Workspace Prefix".to_string());
    fresh_ctx.prompt = "Stable Workspace Prefix\n\nImplement delta task".to_string();

    let (_, _, start_req) = CodexAppServerAdapter::build_handshake_requests(&fresh_ctx);
    assert_eq!(start_req["method"], "thread/start");
    assert_eq!(start_req["params"]["developerInstructions"], "Stable Workspace Prefix");
    assert_eq!(CodexAppServerAdapter::effective_turn_prompt(&fresh_ctx), "Implement delta task");

    let mut resume_ctx = fresh_ctx.clone();
    resume_ctx.session_continuation = Some(SessionContinuation::Resume { session_id: "thread-existing-1".to_string() });
    let (_, _, resume_req) = CodexAppServerAdapter::build_handshake_requests(&resume_ctx);
    assert_eq!(resume_req["method"], "thread/resume");
    assert!(resume_req["params"].get("developerInstructions").is_none(), "thread/resume must not re-inject developerInstructions: {resume_req}");

    let mut fork_ctx = fresh_ctx.clone();
    fork_ctx.session_continuation = Some(SessionContinuation::Fork { session_id: "thread-parent-1".to_string(), });
    let (_, _, fork_req) = CodexAppServerAdapter::build_handshake_requests(&fork_ctx);
    assert_eq!(fork_req["method"], "thread/fork");
    assert!(fork_req["params"].get("developerInstructions").is_none(), "thread/fork must not re-inject developerInstructions: {fork_req}");

    // 3. CodexExecAdapter composes fresh (idempotent) vs resume/fork (minimal delta only) and delivers via stdin (`-`)
    assert_eq!(CodexExecAdapter::compose_prompt(&fresh_ctx), "Stable Workspace Prefix\n\nImplement delta task");
    let fresh_args_already_prefixed = CodexExecAdapter::build_args(&fresh_ctx);
    assert_eq!(fresh_args_already_prefixed.last().map(String::as_str), Some("-"));

    let mut fresh_delta_ctx = sample_ctx(PathBuf::from("."), task);
    fresh_delta_ctx.system_prompt = Some("Stable Workspace Prefix".to_string());
    fresh_delta_ctx.prompt = "Implement delta task".to_string();
    assert_eq!(CodexExecAdapter::compose_prompt(&fresh_delta_ctx), "Stable Workspace Prefix\n\nImplement delta task");
    let fresh_args_joined = CodexExecAdapter::build_args(&fresh_delta_ctx);
    assert_eq!(fresh_args_joined.last().map(String::as_str), Some("-"));

    assert_eq!(CodexExecAdapter::compose_prompt(&resume_ctx), "Implement delta task", "resume exec must strip duplicated system_prompt and send minimal delta");
    let resume_exec_args = CodexExecAdapter::build_args(&resume_ctx);
    assert_eq!(resume_exec_args.last().map(String::as_str), Some("-"));
    assert_eq!(CodexExecAdapter::compose_prompt(&fork_ctx), "Implement delta task");
    let fork_exec_args = CodexExecAdapter::build_args(&fork_ctx);
    assert_eq!(fork_exec_args.last().map(String::as_str), Some("-"));

    // 4. Antigravity preset cache stability metadata & resolve_cache_stable_model
    let orch_neon = find_antigravity_model_preset("gemini-pro-orchestrator-neon").unwrap();
    assert!(orch_neon.dynamic_model_routing);
    assert_eq!(orch_neon.cache_stable_model_id, Some("gemini-4-neon-high"));

    let neon_high = find_antigravity_model_preset("gemini-4-neon-high").unwrap();
    assert!(!neon_high.dynamic_model_routing);
    assert_eq!(neon_high.cache_stable_model_id, Some("gemini-4-neon-high"));

    let pro_preset = find_antigravity_model_preset("pro").unwrap();
    assert!(pro_preset.dynamic_model_routing);
    assert_eq!(pro_preset.cache_stable_model_id, Some("gemini-4-neon-high"));

    assert_eq!(AntigravityConversationAdapter::resolve_cache_stable_model(None, None).request_model, "gemini-4-neon-high");
    assert_eq!(AntigravityConversationAdapter::resolve_cache_stable_model(Some("gemini-pro-orchestrator-neon"), None).request_model, "gemini-4-neon-high");
    assert_eq!(AntigravityConversationAdapter::resolve_cache_stable_model(Some("pro"), None).request_model, "gemini-4-neon-high");
    assert_eq!(AntigravityConversationAdapter::resolve_cache_stable_model(Some("gemini-pro-orchestrator"), None).request_model, "gemini-4-carbon-high");
    assert_eq!(AntigravityConversationAdapter::resolve_cache_stable_model(Some("flash"), None).request_model, "gemini-3.8-flash-high");
    assert_eq!(AntigravityConversationAdapter::resolve_cache_stable_model(Some("claude-sonnet-5-5-high"), None).request_model, "claude-sonnet-5-5-high");

    // 5. Idempotent prompt composition for Antigravity
    let p1 = AntigravityConversationAdapter::compose_prompt_with_system_prefix(Some("SYS PREFIX"), "DELTA");
    assert_eq!(p1, "SYS PREFIX\n\nDELTA");
    let p2 = AntigravityConversationAdapter::compose_prompt_with_system_prefix(Some("SYS PREFIX"), &p1);
    assert_eq!(p2, p1, "compose_prompt_with_system_prefix must be idempotent");
}

#[tokio::test]
async fn api_adapters_cache_retention_gemini_history_compaction_cached_content_fallback_and_agy_lock() {

    static ENV_LOCK2: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = ENV_LOCK2.lock().await;
    unsafe { std::env::set_var("OPENAI_API_KEY", "test-openai-key-2"); std::env::set_var("GEMINI_API_KEY", "test-gemini-key-2"); }

    async fn read_json_body(sock: &mut tokio::net::TcpStream) -> serde_json::Value {
        let mut raw = Vec::new();
        let mut chunk = [0u8; 4096];
        let header_end;
        loop {
            let n = sock.read(&mut chunk).await.unwrap();
            if n == 0 { header_end = None; break; }
            raw.extend_from_slice(&chunk[..n]);
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") { header_end = Some(pos + 4); break; }
        }
        let body_start = match header_end { Some(pos) => pos, None => return serde_json::Value::Null };
        let headers = String::from_utf8_lossy(&raw[..body_start]);
        let content_len = headers.lines().find_map(|line| {
                let (name, val) = line.split_once(':')?;
                if name.trim().eq_ignore_ascii_case("content-length") { val.trim().parse::<usize>().ok() } else { None }
            }).unwrap_or(0);
        while raw.len() < body_start + content_len {
            let n = sock.read(&mut chunk).await.unwrap();
            if n == 0 { break; }
            raw.extend_from_slice(&chunk[..n]);
        }
        serde_json::from_slice(&raw[body_start..body_start + content_len]).unwrap_or_default()
    }

    // 1. CodexApiAdapter: normalizes 80-char key <=64, passes prompt_cache_retention, deduplicates input vs instructions
    let (oai_listener, oai_addr) = bind_mock().await;
    let oai_cap = Arc::new(std::sync::Mutex::new(None::<serde_json::Value>));
    let oai_cap_srv = Arc::clone(&oai_cap);
    let oai_srv = tokio::spawn(async move {
        let (mut sock, _) = oai_listener.accept().await.unwrap();
        let body = read_json_body(&mut sock).await;
        *oai_cap_srv.lock().unwrap() = Some(body);
        let sse = "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-c1\",\"model\":\"gpt-5-codex\",\"output\":[{\"content\":[{\"text\":\"Done\"}]}]}}\n\n";
        let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", sse.len(), sse);
        sock.write_all(resp.as_bytes()).await.unwrap();
    });

    let codex_api = CodexApiAdapter::new().with_endpoint(format!("http://{oai_addr}/v1/responses")).with_default_model("gpt-5-codex");
    let task1 = sample_task("t-oai-cache", vec!["src/**"], IsolationMode::SharedLock);
    let mut ctx1 = sample_ctx(PathBuf::from("."), task1);
    ctx1.system_prompt = Some("Static Master Prefix".to_string());
    ctx1.prompt = "Static Master Prefix\n\nDelta prompt only".to_string();
    ctx1.cache_key = Some("lokiro:44b13fa6-6df1-46a7-8768-0955d21c8f7d:3766635d-dcb9-4635-a2e4-66500e2d0cfb" .to_string());
    ctx1.metadata = json!({ "prompt_cache_retention": "24h" });
    let (tx1, _rx1) = mpsc::channel(16);
    codex_api.execute(ctx1, tx1).await.unwrap();
    oai_srv.await.unwrap();

    let oai_body = oai_cap.lock().unwrap().clone().unwrap();
    assert_eq!(oai_body["prompt_cache_retention"], "24h");
    assert_eq!(oai_body["instructions"], "Static Master Prefix");
    assert_eq!(oai_body["input"], "Delta prompt only", "CodexApiAdapter must not duplicate instructions inside input");
    let sent_key = oai_body["prompt_cache_key"].as_str().unwrap();
    assert!(sent_key.len() <= 64, "sent prompt_cache_key > 64: {sent_key}");

    // 2. GeminiApiAdapter: history compaction + cachedContent 404 fallback to inline systemInstruction
    let huge_history: Vec<ConversationTurn> = (0..10).map(|i| ConversationTurn { role: if i % 2 == 0 { "user" } else { "model" }.to_string(), text: format!("Turn {i} payload: {}", "z".repeat(400)) }).collect();
    let compacted = compact_gemini_conversation_history(&huge_history, 220);
    assert!(compacted.len() < huge_history.len());
    let compacted_tokens: usize = compacted.iter().map(|t| lokiro_core::estimate_tokens(&t.text)).sum();
    assert!(compacted_tokens <= 220, "compacted history exceeded budget: {compacted_tokens} > 220");
    assert!(compacted[0].text.starts_with("Turn 0"));
    assert!(compacted.last().unwrap().text.starts_with("Turn 9"));

    let (gem_listener, gem_addr) = bind_mock().await;
    let gem_bodies = Arc::new(std::sync::Mutex::new(Vec::<serde_json::Value>::new()));
    let gem_bodies_srv = Arc::clone(&gem_bodies);
    let gem_srv = tokio::spawn(async move {
        for idx in 0..2 {
            let (mut sock, _) = gem_listener.accept().await.unwrap();
            let body = read_json_body(&mut sock).await;
            gem_bodies_srv.lock().unwrap().push(body);
            let http_resp = if idx == 0 {
                let err = json!({"error": {"code": 404, "message": "cachedContent expired"}}).to_string();
                format!("HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", err.len(), err)
            } else {
                let ok = json!({ "candidates": [{"content": {"parts": [{"text": "Recovered inline"}]}}] }).to_string();
                format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", ok.len(), ok)
            };
            sock.write_all(http_resp.as_bytes()).await.unwrap();
        }
    });

    let gem_api = GeminiApiAdapter::new().with_base_url(format!("http://{gem_addr}/v1beta")).with_default_model("gemini-2.5-flash").with_max_history_tokens(220);
    let task2 = sample_task("t-gem-cc", vec!["src/**"], IsolationMode::SharedLock);
    let mut ctx2 = sample_ctx(PathBuf::from("."), task2);
    ctx2.system_prompt = Some("Stable Gemini System Prefix".to_string());
    ctx2.conversation_history = huge_history;
    ctx2.prompt = "Current delta".to_string();
    ctx2.metadata = json!({ "gemini_cached_content": "cachedContents/abc123" });
    let (tx2, _rx2) = mpsc::channel(16);
    let gem_out = gem_api.execute(ctx2, tx2).await.unwrap();
    gem_srv.await.unwrap();
    assert_eq!(gem_out.summary, "Recovered inline");

    {
        let recorded_gem = gem_bodies.lock().unwrap();
        assert_eq!(recorded_gem.len(), 2);
        // Attempt 1 sent cachedContent and omitted systemInstruction
        assert_eq!(recorded_gem[0]["cachedContent"], "cachedContents/abc123");
        assert!(recorded_gem[0].get("systemInstruction").is_none());
        assert!(recorded_gem[0]["contents"].as_array().unwrap().len() < 11, "expected compacted contents array");
        // Attempt 2 (after 404 fallback) removed cachedContent and restored inline systemInstruction
        assert!(recorded_gem[1].get("cachedContent").is_none());
        assert_eq!(recorded_gem[1]["systemInstruction"]["parts"][0]["text"], "Stable Gemini System Prefix");
    }

    // 3. AntigravityConversationAdapter cache-stable single-model locking via metadata & builder
    let (agy_listener, agy_addr) = bind_mock().await;
    let agy_models = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let agy_models_srv = Arc::clone(&agy_models);
    let agy_srv = tokio::spawn(async move {
        for _ in 0..4 {
            let (mut sock, _) = agy_listener.accept().await.unwrap();
            let mut raw = vec![0u8; 8192];
            let n = sock.read(&mut raw).await.unwrap();
            let req_text = String::from_utf8_lossy(&raw[..n]).to_string();
            let body_raw = req_text.split("\r\n\r\n").nth(1).unwrap_or("");
            let body_json: serde_json::Value = serde_json::from_str(body_raw).unwrap_or_default();
            let resp_body = if req_text.contains("CreateConversation") {
                agy_models_srv.lock().unwrap().push(body_json["model"].as_str().unwrap_or("").to_string());
                json!({ "conversation": { "id": "conv-stable-lock", "model": body_json["model"], "state": { "runState": "RUN_STATE_RUNNING", "updateTime": "2026-11-30T00:00:00Z", "summary": "" } } })
            } else { json!({ "conversation": { "id": "conv-stable-lock", "state": { "runState": "RUN_STATE_IDLE", "updateTime": "2026-11-30T00:00:02Z", "summary": "Locked OK" } } }) };
            let body_str = resp_body.to_string();
            let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body_str.len(), body_str);
            sock.write_all(resp.as_bytes()).await.unwrap();
        }
    });

    // 3a: via builder `.with_prefer_cache_stable_model(true)`
    let agy_locked = AntigravityConversationAdapter::with_endpoint(
        format!("http://{agy_addr}"), "csrf-lock", None,
    ).with_poll_interval(Duration::from_millis(10)).with_prefer_cache_stable_model(true);
    let task3a = sample_task("t-agy-lock-a", vec!["src/**"], IsolationMode::SharedLock);
    let mut ctx3a = sample_ctx(PathBuf::from("."), task3a);
    ctx3a.model = Some("gemini-pro-orchestrator-neon".to_string());
    let (tx3a, _rx3a) = mpsc::channel(16);
    agy_locked.execute(ctx3a, tx3a).await.unwrap();

    // 3b: via `ctx.metadata["prefer_cache_stable_model"] == true`
    let agy_default = AntigravityConversationAdapter::with_endpoint(
        format!("http://{agy_addr}"), "csrf-lock", None,
    ).with_poll_interval(Duration::from_millis(10));
    let task3b = sample_task("t-agy-lock-b", vec!["src/**"], IsolationMode::SharedLock);
    let mut ctx3b = sample_ctx(PathBuf::from("."), task3b);
    ctx3b.model = Some("pro".to_string());
    ctx3b.metadata = json!({ "prefer_cache_stable_model": true });
    let (tx3b, _rx3b) = mpsc::channel(16);
    agy_default.execute(ctx3b, tx3b).await.unwrap();

    agy_srv.await.unwrap();
    assert_eq!(*agy_models.lock().unwrap(), vec!["gemini-4-neon-high".to_string(), "gemini-4-neon-high".to_string()]);
}

#[tokio::test]
async fn antigravity_conversation_injects_workspace_tag_and_title_prefix() {
    use serde_json::Value;
    use std::sync::Arc;

    let (listener, addr) = bind_mock().await;
    let captured_create = Arc::new(std::sync::Mutex::new(Option::<Value>::None));
    let captured_srv = Arc::clone(&captured_create);

    let srv = tokio::spawn(async move {
        for req_idx in 0..2 {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let mut header_end = None;
            loop {
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 { break; }
                raw.extend_from_slice(&buf[..n]);
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") { header_end = Some(pos + 4); break; }
            }
            let body_start = header_end.unwrap();
            let headers = String::from_utf8_lossy(&raw[..body_start]).to_string();
            let content_len = headers.lines().find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.trim().eq_ignore_ascii_case("content-length").then(|| v.trim().parse::<usize>().ok()).flatten()
                }).unwrap_or(0);
            while raw.len() < body_start + content_len {
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 { break; }
                raw.extend_from_slice(&buf[..n]);
            }
            let body_json: Value = serde_json::from_slice(&raw[body_start..body_start + content_len]).unwrap_or(Value::Null);

            let resp_body = if req_idx == 0 {
                *captured_srv.lock().unwrap() = Some(body_json);
                json!({ "conversation": { "id": "conv-ws-tag-1", "state": { "runState": "RUN_STATE_RUNNING", "updateTime": "2026-12-01T00:00:00Z", "summary": "" } } })
            } else { json!({ "conversation": { "id": "conv-ws-tag-1", "title": "Fix Payment Retry Flow", "state": { "runState": "RUN_STATE_IDLE", "updateTime": "2026-12-01T00:00:02Z", "summary": "Done" } } }) };
            write_http_json(&mut sock, "200 OK", &resp_body).await;
        }
    });

    let adapter = AntigravityConversationAdapter::with_endpoint(format!("http://{addr}"), "csrf-ws", None).with_poll_interval(Duration::from_millis(20));

    let mut task = sample_task("t-ws-tag", vec!["src/**"], IsolationMode::SharedLock);
    task.title = "Very verbose raw user requirement sentence that should never override native Antigravity auto-titling".to_string();
    let mut ctx = sample_ctx(PathBuf::from("/tmp/atlas-payments"), task);
    ctx.workspace_id = "abcdef12-9999-4444-8888-000000000001".to_string();

    let (tx, mut rx) = mpsc::channel(32);
    let outcome = adapter.execute(ctx, tx).await.unwrap();
    assert_eq!(outcome.summary, "Done");
    assert_eq!(outcome.raw_output.as_ref().and_then(|v| v.get("generated_title")).and_then(Value::as_str), Some("Fix Payment Retry Flow"), "expected native generated_title extracted into raw_output");

    let mut progress_msgs = Vec::new();
    while let Ok(evt) = rx.try_recv() { if let AdapterEvent::Progress { message, .. } = evt { progress_msgs.push(message); } }
    assert!(progress_msgs.iter().all(|m| !m.contains("Very verbose raw user requirement")), "progress log should stay concise and not embed raw long task title: {progress_msgs:?}");

    let create_req = captured_create.lock().unwrap().clone().expect("CreateConversation payload should be captured");
    let tags: Vec<&str> = create_req["tags"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(tags.contains(&"workspace:abcdef12"), "expected workspace:<short_id> tag, got {tags:?}");
    assert!(create_req.get("title").is_none(), "default CreateConversation must omit title to let Antigravity generate it natively, got {create_req}");

    srv.await.unwrap();
}

#[tokio::test]
async fn antigravity_conversation_title_required_fallback_and_force_override() {
    use lokiro_runtime::antigravity::{ compact_fallback_conversation_title, extract_generated_conversation_title };
    use serde_json::Value;
    use std::sync::Arc;

    // 1. Unit checks for title extraction & compaction helpers
    assert_eq!(extract_generated_conversation_title(&json!({ "title": "精简任务标题", "state": { "title": "Secondary", "summary": "New Conversation" } })).as_deref(), Some("精简任务标题"));
    assert_eq!(extract_generated_conversation_title(&json!({ "title": "[atlas] Lokiro: raw prompt", "state": { "title": "State Title Wins", "summary": "Fallback Summary" } })).as_deref(), Some("State Title Wins"));
    assert_eq!(extract_generated_conversation_title(&json!({ "state": { "summary": "Optimize DAG Scheduler" } })).as_deref(), Some("Optimize DAG Scheduler"));
    assert_eq!(extract_generated_conversation_title(&json!({ "state": { "summary": "[atlas] Lokiro: noisy" } })), None);
    assert_eq!(extract_generated_conversation_title(&json!({ "state": { "summary": "Lokiro: noisy" } })), None);
    assert_eq!(extract_generated_conversation_title(&json!({ "state": { "summary": "Done" } })), None);
    let compacted = compact_fallback_conversation_title("[atlas-payments] Lokiro: [atlas-payments] Lokiro Shared (3 subtasks): 当前发起的任务和子任务标题过长且难读，希望复用原有的原生自动标题生成能力并且不要覆盖");
    assert!(!compacted.contains("Lokiro") && !compacted.contains("[atlas-payments]"), "expected redundant prefixes stripped, got '{compacted}'");
    assert!(compacted.chars().count() <= 24, "expected compact Chinese fallback title, got '{compacted}'");

    // 2. Server requires `title` on CreateConversation -> 400 retry injects compact fallback title once
    let (listener, addr) = bind_mock().await;
    let captured_reqs = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let captured_srv = Arc::clone(&captured_reqs);

    let srv = tokio::spawn(async move {
        // Expect 3 requests for Case A (Create->400 missing title, Create->200 with compact title, Get->200)
        // + 2 requests for Case B (Create with force_conversation_title->200, Get->200)
        for req_idx in 0..5 {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let mut header_end = None;
            loop {
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 { break; }
                raw.extend_from_slice(&buf[..n]);
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") { header_end = Some(pos + 4); break; }
            }
            let body_start = header_end.unwrap();
            let headers = String::from_utf8_lossy(&raw[..body_start]).to_string();
            let content_len = headers.lines().find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.trim().eq_ignore_ascii_case("content-length").then(|| v.trim().parse::<usize>().ok()).flatten()
                }).unwrap_or(0);
            while raw.len() < body_start + content_len {
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 { break; }
                raw.extend_from_slice(&buf[..n]);
            }
            let body_json: Value = serde_json::from_slice(&raw[body_start..body_start + content_len]).unwrap_or(Value::Null);

            let (status_line, resp_body) = match req_idx {
                0 => {
                    captured_srv.lock().unwrap().push(body_json);
                    ("HTTP/1.1 400 Bad Request", json!({ "code": "invalid_argument", "message": "title is required" }))
                }
                1 => {
                    captured_srv.lock().unwrap().push(body_json);
                    ("HTTP/1.1 200 OK", json!({ "conversation": { "id": "conv-fallback-1", "state": { "runState": "RUN_STATE_RUNNING", "updateTime": "2026-12-01T00:00:00Z", "summary": "" } } }))
                }
                2 => ("HTTP/1.1 200 OK", json!({ "conversation": { "id": "conv-fallback-1", "state": { "runState": "RUN_STATE_IDLE", "updateTime": "2026-12-01T00:00:02Z", "title": "优化任务标题展示", "summary": "Completed task" } } })),
                3 => {
                    captured_srv.lock().unwrap().push(body_json);
                    ("HTTP/1.1 200 OK", json!({ "conversation": { "id": "conv-forced-1", "state": { "runState": "RUN_STATE_RUNNING", "updateTime": "2026-12-01T00:00:00Z", "summary": "" } } }))
                }
                _ => ("HTTP/1.1 200 OK", json!({ "conversation": { "id": "conv-forced-1", "title": "Explicit Override Title", "state": { "runState": "RUN_STATE_IDLE", "updateTime": "2026-12-01T00:00:03Z", "summary": "Finished" } } })),
            };
            let body_str = serde_json::to_string(&resp_body).unwrap();
            let http_resp = format!("{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body_str.len(), body_str);
            sock.write_all(http_resp.as_bytes()).await.unwrap();
        }
    });

    let adapter = AntigravityConversationAdapter::with_endpoint(format!("http://{addr}"), "csrf-fb", None).with_poll_interval(Duration::from_millis(15));

    // Case A: default omit -> 400 title required -> compact fallback retry
    let mut task_a = sample_task("t-fb-title", vec!["src/**"], IsolationMode::SharedLock);
    task_a.title = "[atlas] Lokiro: Refactor authentication middleware and normalize error payloads across every API gateway handler".to_string();
    let ctx_a = sample_ctx(PathBuf::from("/tmp/atlas"), task_a);
    let (tx_a, _rx_a) = mpsc::channel(16);
    let outcome_a = adapter.execute(ctx_a, tx_a).await.unwrap();
    assert_eq!(outcome_a.raw_output.as_ref().and_then(|v| v.get("generated_title")).and_then(Value::as_str), Some("优化任务标题展示"));
    assert_eq!(outcome_a.raw_output.as_ref().and_then(|v| v.get("fallback_used")).and_then(Value::as_bool), Some(false), "title-only retry should not mark model fallback_used=true");

    // Case B: force_conversation_title=true sends cleaned title without `[ws] Lokiro:` prefix
    let task_b = sample_task("t-force-title", vec!["src/**"], IsolationMode::SharedLock);
    let mut ctx_b = sample_ctx(PathBuf::from("/tmp/atlas"), task_b);
    ctx_b.metadata = json!({ "force_conversation_title": true, "conversation_title": "[atlas] Lokiro: Explicit Override Title" });
    let (tx_b, _rx_b) = mpsc::channel(16);
    let outcome_b = adapter.execute(ctx_b, tx_b).await.unwrap();
    assert_eq!(outcome_b.raw_output.as_ref().and_then(|v| v.get("generated_title")).and_then(Value::as_str), Some("Explicit Override Title"));

    srv.await.unwrap();

    let reqs = captured_reqs.lock().unwrap();
    assert_eq!(reqs.len(), 3);
    assert!(reqs[0].get("title").is_none(), "initial CreateConversation should omit title");
    let retry_title = reqs[1]["title"].as_str().expect("retry after 400 title-required must include compact fallback title");
    assert!(!retry_title.starts_with("[atlas]") && !retry_title.contains("Lokiro:"), "fallback title must strip redundant prefixes, got '{retry_title}'");
    assert!(retry_title.len() <= 50, "fallback title must be compacted, got '{retry_title}'");
    assert_eq!(reqs[2]["title"].as_str(), Some("Explicit Override Title"), "force_conversation_title=true should send cleaned title without workspace prefix");
}

#[tokio::test]
async fn worktree_conflict_precommitted_merge_and_idempotent_already_merged_branch() {
    use lokiro_runtime::MergeWorktreeOutcome;

    let temp = TempDirGuard::new("lokiro-wt-precommit");
    let repo = &temp.path;

    run_git_cmd(repo, &["init", "-b", "main"]).await;
    run_git_cmd(repo, &["config", "user.email", "test@lokiro.local"]).await;
    run_git_cmd(repo, &["config", "user.name", "Lokiro Test"]).await;

    std::fs::write(repo.join("shared.txt"), "base line\n").unwrap();
    run_git_cmd(repo, &["add", "-A"]).await;
    run_git_cmd(repo, &["commit", "-m", "initial"]).await;

    let mgr = WorktreeManager::new();
    let wt = mgr.create_worktree(repo, "run-precommit1", "task-precommit1", None).await.expect("create worktree 1");

    // Diverge on both worktree branch and main to create a conflict.
    std::fs::write(wt.worktree_path.join("shared.txt"), "worktree edit\n").unwrap();
    mgr.commit_worktree_changes(&wt.worktree_path, "worktree change").await.expect("commit worktree 1");

    std::fs::write(repo.join("shared.txt"), "main edit\n").unwrap();
    run_git_cmd(repo, &["add", "-A"]).await;
    run_git_cmd(repo, &["commit", "-m", "main change"]).await;

    assert!(!mgr.is_branch_merged_into(repo, &wt.branch, "main").await);
    assert!(!mgr.is_target_merged_into_worktree(&wt.worktree_path, "main").await);

    let first_attempt = mgr.merge_worktree_to_base_detailed(repo, &wt.branch, "main").await.expect("detailed merge outcome");
    assert!(matches!(first_attempt, MergeWorktreeOutcome::Conflict(_)));

    let unmerged = mgr.prepare_conflict_resolution_worktree(&wt.worktree_path, "main").await.expect("prepare conflict");
    assert_eq!(unmerged, vec!["shared.txt".to_string()]);

    // Simulate an agent resolving conflicts AND pre-committing the merge inside the worktree.
    std::fs::write(wt.worktree_path.join("shared.txt"), "main edit\nworktree edit\n").unwrap();
    run_git_cmd(&wt.worktree_path, &["add", "-A"]).await;
    run_git_cmd(&wt.worktree_path, &["commit", "-m", "agent precommitted merge"]).await;

    assert!(mgr.is_target_merged_into_worktree(&wt.worktree_path, "main").await);

    // Calling prepare_conflict_resolution_worktree again on an already-resolved clean worktree
    // must return Ok(empty) cleanly without failing or aborting.
    let re_prepared = mgr.prepare_conflict_resolution_worktree(&wt.worktree_path, "main").await.expect("re-prepare already resolved worktree");
    assert!(re_prepared.is_empty());

    // Calling commit_conflict_resolution when MERGE_HEAD is gone and tree is clean must return HEAD cleanly.
    let committed_sha = mgr.commit_conflict_resolution(&wt.worktree_path, "lokiro finalize conflict").await.expect("commit precommitted conflict resolution");
    assert!(!committed_sha.is_empty());

    // Merge into main succeeds.
    let merged = mgr.merge_worktree_to_base_detailed(repo, &wt.branch, "main").await.expect("merge resolved branch");
    let first_merge_sha = match merged { MergeWorktreeOutcome::Merged { merge_sha, .. } => merge_sha, other => panic!("expected Merged, got {other:?}") };
    assert!(mgr.is_branch_merged_into(repo, &wt.branch, "main").await);

    // Idempotent second merge of an already-merged branch returns Merged with the same HEAD SHA.
    let merged_again = mgr.merge_worktree_to_base_detailed(repo, &wt.branch, "main").await.expect("idempotent re-merge");
    match merged_again {
        MergeWorktreeOutcome::Merged { merge_sha, merged_files, .. } => { assert_eq!(merge_sha, first_merge_sha); assert!(merged_files.is_empty()); }
        other => panic!("expected idempotent Merged, got {other:?}"),
    }

    // Also verify active MERGE_HEAD commits cleanly even when resolution matches one side identically.
    let wt2 = mgr.create_worktree(repo, "run-two00002", "task-two0002", None).await.expect("create worktree 2");
    std::fs::write(wt2.worktree_path.join("shared.txt"), "branch 2 exact\n").unwrap();
    mgr.commit_worktree_changes(&wt2.worktree_path, "wt2 change").await.expect("commit wt2");
    std::fs::write(repo.join("shared.txt"), "main override\n").unwrap();
    run_git_cmd(repo, &["add", "-A"]).await;
    run_git_cmd(repo, &["commit", "-m", "main override"]).await;

    let unmerged2 = mgr.prepare_conflict_resolution_worktree(&wt2.worktree_path, "main").await.expect("prepare conflict 2");
    assert_eq!(unmerged2, vec!["shared.txt".to_string()]);
    // Resolve to match worktree HEAD (`ours`) identically!
    std::fs::write(wt2.worktree_path.join("shared.txt"), "branch 2 exact\n").unwrap();
    let merge_commit_sha = mgr.commit_conflict_resolution(&wt2.worktree_path, "resolve keeping ours").await.expect("commit merge matching ours identically");
    assert!(!merge_commit_sha.is_empty());
    assert!(mgr.is_target_merged_into_worktree(&wt2.worktree_path, "main").await);
}

#[tokio::test]
async fn antigravity_adapter_handles_error_waiting_states_and_extracts_transcript_assistant_text() {

    // 1. RUN_STATE_ERROR fails fast instead of polling forever.
    {
        let (listener, addr) = bind_mock().await;
        let srv = tokio::spawn(async move {
            for i in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 8192];
                let _ = sock.read(&mut buf).await.unwrap();
                let resp = if i == 0 {
                    conv_json("conv-err-1", "RUN_STATE_RUNNING", "")
                } else { json!({ "conversation": { "id": "conv-err-1", "state": { "runState": "RUN_STATE_ERROR", "error": "model backend crashed" } } }) };
                let body = serde_json::to_string(&resp).unwrap();
                let http = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                sock.write_all(http.as_bytes()).await.unwrap();
            }
        });

        let adapter = AntigravityConversationAdapter::with_endpoint(format!("http://{addr}"), "csrf-err", None).with_poll_interval(Duration::from_millis(10));
        let task = sample_task("t-err", vec!["src/**"], IsolationMode::SharedLock);
        let ctx = sample_ctx(PathBuf::from("."), task);
        let (tx, mut rx) = mpsc::channel(16);
        let err = adapter.execute(ctx, tx).await.expect_err("RUN_STATE_ERROR must fail fast");
        let msg = err.to_string();
        assert!(msg.contains("RUN_STATE_ERROR"), "unexpected error: {msg}");
        assert!(msg.contains("model backend crashed"), "unexpected error: {msg}");
        let mut saw_error_state = false;
        while let Ok(evt) = rx.try_recv() {
            if let AdapterEvent::ConversationState { run_state, .. } = evt
                && run_state == "RUN_STATE_ERROR"
            { saw_error_state = true; }
        }
        assert!(saw_error_state, "expected ConversationState(RUN_STATE_ERROR)");
        srv.await.unwrap();
    }

    // 2. RUN_STATE_WAITING_FOR_USER emits ConversationState and breaks cleanly after bounded polls.
    {
        let (listener, addr) = bind_mock().await;
        let srv = tokio::spawn(async move {
            for i in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 8192];
                let _ = sock.read(&mut buf).await.unwrap();
                let resp = if i == 0 {
                    conv_json("conv-wait-1", "RUN_STATE_RUNNING", "")
                } else { conv_json("conv-wait-1", "RUN_STATE_WAITING_FOR_USER", "Waiting for user confirmation") };
                let body = serde_json::to_string(&resp).unwrap();
                let http = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                sock.write_all(http.as_bytes()).await.unwrap();
            }
        });

        let adapter = AntigravityConversationAdapter::with_endpoint(
            format!("http://{addr}"), "csrf-wait", None,
        ).with_poll_interval(Duration::from_millis(10)).with_waiting_state_max_polls(2);
        let task = sample_task("t-wait", vec!["src/**"], IsolationMode::SharedLock);
        let ctx = sample_ctx(PathBuf::from("."), task);
        let (tx, mut rx) = mpsc::channel(16);
        let err = adapter.execute(ctx, tx).await.expect_err("RUN_STATE_WAITING_FOR_USER must fail after bounded polls");
        let msg = err.to_string();
        assert!(msg.contains("RUN_STATE_WAITING_FOR_USER"), "unexpected error: {msg}");
        let mut saw_waiting_state = false;
        while let Ok(evt) = rx.try_recv() {
            if let AdapterEvent::ConversationState { run_state, .. } = evt
                && run_state == "RUN_STATE_WAITING_FOR_USER"
            { saw_waiting_state = true; }
        }
        assert!(saw_waiting_state, "expected ConversationState(RUN_STATE_WAITING_FOR_USER)");
        srv.await.unwrap();
    }

    // 3. Transcript assistant text extraction populates raw_output["assistant_text"] and fills generic summary.
    {
        let tmp_brain = TempDirGuard::new("lokiro-tr-assist");
        let conv_id = "conv-transcript-assist-1";
        let logs_dir = tmp_brain.path.join(conv_id).join(".system_generated").join("logs");
        std::fs::create_dir_all(&logs_dir).unwrap();
        let transcript_path = logs_dir.join("transcript.jsonl");

        let mut content = String::new();
        let pad_line = format!("{{\"step_index\":0,\"type\":\"USER_INPUT\",\"content\":\"{}\"}}\n", "p".repeat(2048));
        for _ in 0..40 { content.push_str(&pad_line); }
        content.push_str("{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"model\":\"gemini-pro-orchestrator-neon\",\"tool_calls\":[{\"name\":\"read_file\"}]}\n");
        content.push_str("{\"step_index\":2,\"source\":\"MODEL\",\"type\":\"GENERIC\",\"content\":\"raw tool output must be ignored\"}\n");
        content.push_str("{\"step_index\":3,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"model\":\"gemini-pro-orchestrator-neon\",\"response\":\"{\\\"approved\\\": true, \\\"feedback\\\": \\\"Preserved all counterparty invariants.\\\"}\"}\n");
        std::fs::write(&transcript_path, content).unwrap();

        let (listener, addr) = bind_mock().await;
        let srv = tokio::spawn(async move {
            for i in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 8192];
                let _ = sock.read(&mut buf).await.unwrap();
                let resp = if i == 0 {
                    conv_json(conv_id, "RUN_STATE_RUNNING", "")
                } else { json!({ "conversation": { "id": conv_id, "state": { "runState": "RUN_STATE_IDLE", "updateTime": "2026-12-01T00:00:05Z", "summary": "New Conversation" } } }) };
                let body = serde_json::to_string(&resp).unwrap();
                let http = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                sock.write_all(http.as_bytes()).await.unwrap();
            }
        });

        let adapter = AntigravityConversationAdapter::with_endpoint(
            format!("http://{addr}"), "csrf-tr", None,
        ).with_poll_interval(Duration::from_millis(10)).with_brain_dir(&tmp_brain.path);

        let task = sample_task("t-tr-assist", vec!["src/**"], IsolationMode::SharedLock);
        let ctx = sample_ctx(PathBuf::from("."), task);
        let (tx, _rx) = mpsc::channel(16);
        let outcome = adapter.execute(ctx, tx).await.unwrap();
        let raw = outcome.raw_output.expect("raw_output");
        let expected = r#"{"approved": true, "feedback": "Preserved all counterparty invariants."}"#;
        assert_eq!(raw["assistant_text"], expected);
        assert_eq!(outcome.summary, expected);
        srv.await.unwrap();
    }
}

#[test]
fn antigravity_cli_build_args_prepends_system_prompt_without_duplication() {
    let task = sample_task("t-agy-cli", vec!["src/**"], IsolationMode::ReadOnly);
    let mut ctx = sample_ctx(PathBuf::from("."), task);
    ctx.system_prompt = Some("Static Master Prefix".to_string());
    ctx.prompt = "Task body".to_string();

    let args = AntigravityCliAdapter::build_args(&ctx);
    let p_idx = args.iter().position(|a| a == "-p").unwrap();
    assert_eq!(args[p_idx + 1], "Static Master Prefix\n\nTask body");

    // If prompt already starts with system_prompt, do not double-prepend
    ctx.prompt = "Static Master Prefix\n\nTask body".to_string();
    let args2 = AntigravityCliAdapter::build_args(&ctx);
    let p_idx2 = args2.iter().position(|a| a == "-p").unwrap();
    assert_eq!(args2[p_idx2 + 1], "Static Master Prefix\n\nTask body");
}

#[test]
fn antigravity_project_path_normalization_and_parent_child_isolation() {
    assert_eq!(normalize_antigravity_project_path("file:///D:/Users/Desktop/home/code/coding_space/"), "D:/Users/Desktop/home/code/coding_space");
    assert_eq!(normalize_antigravity_project_path("file:///d%3A/Users/Desktop/home/code/coding_space"), "D:/Users/Desktop/home/code/coding_space");
    assert_eq!(normalize_antigravity_project_path("file://localhost/D:/Users/My%20Project/"), "D:/Users/My Project");
    assert_eq!(normalize_antigravity_project_path("file:///home/dev/beluga-claw/"), "/home/dev/beluga-claw");
    assert_eq!(normalize_antigravity_project_path("file://fileserver/share/repo/"), "//fileserver/share/repo");

    // Equivalent Windows paths & file:/// URIs match strictly
    assert!(antigravity_project_path_matches(r"D:\Users\Desktop\home\code\coding_space", "file:///d%3A/Users/Desktop/home/code/coding_space/"));

    // Parent directory (beluga-claw) and child directory (lokiro) MUST NOT false-match!
    assert!(!antigravity_project_path_matches(r"D:\Users\Desktop\home\code\coding_space", r"D:\Users\Desktop\home\code\coding_space\lokiro"));
    assert!(!antigravity_project_path_matches(r"D:\Users\Desktop\home\code\coding_space\lokiro", "file:///D:/Users/Desktop/home/code/coding_space"));
}

#[test]
fn antigravity_cli_project_env_action_prevents_cross_workspace_leak() {
    let host_root = PathBuf::from(r"D:\Users\Desktop\home\code\coding_space\lokiro");
    let beluga_root = PathBuf::from(r"D:\Users\Desktop\home\code\coding_space");

    // 1. Explicit workspace binding always wins
    let task = sample_task("t-cli-1", vec!["src/**"], IsolationMode::ReadOnly);
    let mut ctx = sample_ctx(beluga_root.clone(), task);
    ctx.metadata = json!({ "antigravity_project_id": "proj-beluga" });
    assert_eq!(AntigravityCliAdapter::resolve_project_env_action(&ctx, Some(&host_root)), CliProjectEnvAction::Set("proj-beluga".to_string()));

    // 2. Non-host workspace without explicit binding removes inherited ANTIGRAVITY_PROJECT_ID
    ctx.metadata = json!({});
    assert_eq!(AntigravityCliAdapter::resolve_project_env_action(&ctx, Some(&host_root)), CliProjectEnvAction::Remove);

    // 3. Host workspace inherits ANTIGRAVITY_PROJECT_ID
    let task_host = sample_task("t-cli-2", vec!["src/**"], IsolationMode::ReadOnly);
    let ctx_host = sample_ctx(PathBuf::from("d:/users/desktop/home/code/coding_space/lokiro/"), task_host);
    assert_eq!(AntigravityCliAdapter::resolve_project_env_action(&ctx_host, Some(&host_root)), CliProjectEnvAction::Inherit);
}

async fn read_http_request(sock: &mut tokio::net::TcpStream) -> (String, String) {
    use tokio::io::AsyncReadExt;
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let (mut content_length, mut header_end) = (None, None);
    loop {
        let n = sock.read(&mut buf).await.unwrap();
        if n == 0 { break; }
        raw.extend_from_slice(&buf[..n]);
        if header_end.is_none() && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = Some(pos + 4);
            content_length = String::from_utf8_lossy(&raw[..pos]).lines().find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.trim().eq_ignore_ascii_case("content-length").then(|| v.trim().parse::<usize>().ok()).flatten()
            });
        }
        if let Some(end) = header_end && raw.len() >= end + content_length.unwrap_or(0) { break; }
    }
    let text = String::from_utf8_lossy(&raw).into_owned();
    let path = text.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("").to_string();
    let body = text.split_once("\r\n\r\n").map(|(_, b)| b.to_string()).unwrap_or_default();
    (path, body)
}

async fn write_http_json(sock: &mut tokio::net::TcpStream, status: &str, body: &serde_json::Value) {
    use tokio::io::AsyncWriteExt;
    let text = serde_json::to_string(body).unwrap();
    let http = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
    sock.write_all(http.as_bytes()).await.unwrap();
}

async fn read_raw_http(sock: &mut tokio::net::TcpStream) -> String {
    use tokio::io::AsyncReadExt;
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let (mut content_length, mut header_end) = (None, None);
    while let Ok(n) = sock.read(&mut buf).await {
        if n == 0 { break; }
        raw.extend_from_slice(&buf[..n]);
        if header_end.is_none() && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = Some(pos + 4);
            content_length = String::from_utf8_lossy(&raw[..pos]).lines().find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.trim().eq_ignore_ascii_case("content-length").then(|| v.trim().parse::<usize>().ok()).flatten()
            });
        }
        if let Some(end) = header_end && raw.len() >= end + content_length.unwrap_or(0) { break; }
    }
    String::from_utf8_lossy(&raw).into_owned()
}

async fn spawn_raw_http_mock<F, Fut>(max_reqs: Option<usize>, handler: F) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>)
where
    F: Fn(usize, String) -> Fut + Send + Sync + 'static, Fut: std::future::Future<Output = (String, String, serde_json::Value)> + Send,
{
    let (listener, addr) = bind_mock().await;
    let handler = Arc::new(handler);
    let handle = tokio::spawn(async move {
        let mut idx = 0usize;
        while max_reqs.is_none_or(|m| idx < m) {
            let Ok((mut sock, _)) = listener.accept().await else { break; };
            let cur = idx;
            idx += 1;
            let h = handler.clone();
            tokio::spawn(async move {
                let req = read_raw_http(&mut sock).await;
                if req.is_empty() { return; }
                let (status, ctype, body) = h(cur, req).await;
                let text = serde_json::to_string(&body).unwrap();
                let resp = format!("HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
                let _ = tokio::io::AsyncWriteExt::write_all(&mut sock, resp.as_bytes()).await;
            });
        }
    });
    (addr, handle)
}

fn conv_json(id: &str, state: &str, summary: &str) -> serde_json::Value {
    json!({ "conversation": { "id": id, "state": { "runState": state, "summary": summary } } })
}

async fn bind_mock() -> (tokio::net::TcpListener, std::net::SocketAddr) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = l.local_addr().unwrap();
    (l, a)
}

async fn next_req(l: &tokio::net::TcpListener) -> (tokio::net::TcpStream, String, String, serde_json::Value) {
    let (mut sock, _) = l.accept().await.unwrap();
    let (path, raw) = read_http_request(&mut sock).await;
    let body: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
    (sock, path, raw, body)
}

async fn spawn_http_json_mock<F, Fut>(max_reqs: Option<usize>, handler: F) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>)
where
    F: Fn(usize, String) -> Fut + Send + Sync + 'static, Fut: std::future::Future<Output = (&'static str, serde_json::Value)> + Send,
{
    let h = Arc::new(handler);
    spawn_raw_http_mock(max_reqs, move |i, req| {
        let f = h.clone();
        async move {
            let (st, v) = f(i, req).await;
            (st.to_string(), "application/json".to_string(), v)
        }
    }).await
}

#[tokio::test]
async fn antigravity_conversation_explicit_binding_and_host_fast_path_take_precedence() {

    let host_root = PathBuf::from(r"D:\Users\Desktop\home\code\coding_space\lokiro");
    let beluga_root = PathBuf::from(r"D:\Users\Desktop\home\code\coding_space");

    // 1. Explicit `antigravity_project_id` bypasses ListProjects/CreateProject (0 extra RPCs).
    {
        let (listener, addr) = bind_mock().await;
        let srv = tokio::spawn(async move {
            let mut seen_paths = Vec::new();
            let mut sent_project_id = None;
            for i in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (path, body) = read_http_request(&mut sock).await;
                seen_paths.push(path.clone());
                if i == 0 {
                    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
                    sent_project_id = parsed["projectId"].as_str().map(ToString::to_string);
                    write_http_json(&mut sock, "200 OK", &json!({ "conversation": { "id": "conv-explicit-1", "projectId": "proj-beluga-explicit", "state": { "runState": "RUN_STATE_RUNNING", "summary": "" } } })).await;
                } else {
                    write_http_json(&mut sock, "200 OK", &json!({ "conversation": { "id": "conv-explicit-1", "projectId": "proj-beluga-explicit", "state": { "runState": "RUN_STATE_IDLE", "summary": "Done explicit" } } })).await;
                }
            }
            (seen_paths, sent_project_id)
        });

        let adapter = AntigravityConversationAdapter::with_endpoint(
            format!("http://{addr}"), "csrf-exp", Some("proj-lokiro-host".to_string()),
        ).with_host_workspace_root(&host_root).with_auto_resolve_project(true).with_poll_interval(Duration::from_millis(10));

        let task = sample_task("t-exp", vec!["src/**"], IsolationMode::GitWorktree);
        let mut ctx = sample_ctx(beluga_root.clone(), task);
        ctx.metadata = json!({ "workspace_name": "beluga-claw", "antigravity_project_id": "proj-beluga-explicit" });
        let (tx, _rx) = mpsc::channel(16);
        let outcome = adapter.execute(ctx, tx).await.unwrap();
        let raw = outcome.raw_output.unwrap();
        assert_eq!(raw["project_id"], "proj-beluga-explicit");
        assert_eq!(raw["project_resolution_source"], "workspace_binding");
        assert_eq!(raw["returned_project_id"], "proj-beluga-explicit");
        assert_eq!(raw["project_mismatch"], false);

        let (seen_paths, sent_pid) = srv.await.unwrap();
        assert_eq!(seen_paths.len(), 2);
        assert!(seen_paths[0].ends_with("/CreateConversation"));
        assert_eq!(sent_pid.as_deref(), Some("proj-beluga-explicit"));
    }

    // 2. Host workspace fast path (even with relative `.`) reuses host project ID with 0 extra RPCs.
    {
        let (listener, addr) = bind_mock().await;
        let srv = tokio::spawn(async move {
            let mut sent_project_id = None;
            for i in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (_path, body) = read_http_request(&mut sock).await;
                if i == 0 {
                    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
                    sent_project_id = parsed["projectId"].as_str().map(ToString::to_string);
                    write_http_json(&mut sock, "200 OK", &json!({ "conversation": { "id": "conv-host-1", "projectId": "proj-lokiro-host", "state": { "runState": "RUN_STATE_RUNNING", "summary": "" } } })).await;
                } else {
                    write_http_json(&mut sock, "200 OK", &json!({ "conversation": { "id": "conv-host-1", "projectId": "proj-lokiro-host", "state": { "runState": "RUN_STATE_IDLE", "summary": "Host done" } } })).await;
                }
            }
            sent_project_id
        });

        let adapter = AntigravityConversationAdapter::with_endpoint(
            format!("http://{addr}"), "csrf-host", Some("proj-lokiro-host".to_string()),
        ).with_host_workspace_root(&host_root).with_auto_resolve_project(true).with_poll_interval(Duration::from_millis(10));

        let task = sample_task("t-host", vec!["src/**"], IsolationMode::GitWorktree);
        let ctx = sample_ctx(PathBuf::from("."), task);
        let (tx, _rx) = mpsc::channel(16);
        let outcome = adapter.execute(ctx, tx).await.unwrap();
        let raw = outcome.raw_output.unwrap();
        assert_eq!(raw["project_id"], "proj-lokiro-host");
        assert_eq!(raw["project_resolution_source"], "host_env_matched");
        assert_eq!(raw["project_mismatch"], false);
        assert_eq!(srv.await.unwrap().as_deref(), Some("proj-lokiro-host"));
    }
}

#[tokio::test]
async fn antigravity_conversation_auto_matches_list_projects_and_creates_when_missing() {

    let host_root = PathBuf::from(r"D:\Users\Desktop\home\code\coding_space\lokiro");
    let beluga_root = PathBuf::from(r"D:\Users\Desktop\home\code\coding_space");

    // 1. ListProjects returns both lokiro (child) and beluga-claw (parent via file:/// URI);
    //    adapter strictly matches beluga-claw and sends its projectId.
    {
        let (listener, addr) = bind_mock().await;
        let srv = tokio::spawn(async move {
            let mut create_pid = None;
            let mut create_title = None;
            for i in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (path, body) = read_http_request(&mut sock).await;
                if i == 0 {
                    assert!(path.ends_with("/product.v1.ProjectService/ListProjects"));
                    write_http_json(
                        &mut sock, "200 OK",
                        &json!({
                            "projects": [
                                { "id": "proj-lokiro", "name": "lokiro", "workspacePaths": ["D:/Users/Desktop/home/code/coding_space/lokiro"] },
                                { "id": "proj-beluga", "name": "beluga-claw", "workspaceUris": ["file:///d%3A/Users/Desktop/home/code/coding_space/"] }
                            ]
                        }),
                    ).await;
                } else if i == 1 {
                    assert!(path.ends_with("/product.v1.ConversationService/CreateConversation"));
                    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
                    create_pid = parsed["projectId"].as_str().map(ToString::to_string);
                    create_title = parsed["title"].as_str().map(ToString::to_string);
                    write_http_json(&mut sock, "200 OK", &json!({ "conversation": { "id": "conv-match-1", "projectId": "proj-beluga", "state": { "runState": "RUN_STATE_RUNNING", "summary": "" } } })).await;
                } else {
                    write_http_json(&mut sock, "200 OK", &json!({ "conversation": { "id": "conv-match-1", "projectId": "proj-beluga", "state": { "runState": "RUN_STATE_IDLE", "summary": "Matched beluga" } } })).await;
                }
            }
            (create_pid, create_title)
        });

        let adapter = AntigravityConversationAdapter::with_endpoint(
            format!("http://{addr}"), "csrf-match", Some("proj-lokiro".to_string()),
        ).with_host_workspace_root(&host_root).with_auto_resolve_project(true).with_poll_interval(Duration::from_millis(10));

        let task = sample_task("t-beluga", vec!["src/**"], IsolationMode::GitWorktree);
        let mut ctx = sample_ctx(beluga_root.clone(), task);
        ctx.metadata = json!({ "workspace_name": "beluga-claw" });
        let (tx, _rx) = mpsc::channel(16);
        let outcome = adapter.execute(ctx, tx).await.unwrap();
        let raw = outcome.raw_output.unwrap();
        assert_eq!(raw["project_id"], "proj-beluga");
        assert_eq!(raw["project_resolution_source"], "ls_project_match");
        assert_eq!(raw["returned_project_id"], "proj-beluga");
        assert_eq!(raw["project_mismatch"], false);

        let (create_pid, create_title) = srv.await.unwrap();
        assert_eq!(create_pid.as_deref(), Some("proj-beluga"));
        assert!(create_title.is_none(), "default CreateConversation must omit title to preserve native Antigravity auto-titling, got: {create_title:?}");
    }

    // 2. ListProjects misses beluga-claw -> CreateProject creates proj-created-beluga -> used in CreateConversation.
    {
        let (listener, addr) = bind_mock().await;
        let srv = tokio::spawn(async move {
            let mut created_req_body = None;
            let mut conv_project_id = None;
            for i in 0..4 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (path, body) = read_http_request(&mut sock).await;
                match i {
                    0 => {
                        assert!(path.ends_with("/product.v1.ProjectService/ListProjects"));
                        write_http_json(&mut sock, "200 OK", &json!({ "projects": [{ "id": "proj-lokiro", "name": "lokiro", "workspacePaths": ["D:/Users/Desktop/home/code/coding_space/lokiro"] }] })).await;
                    }
                    1 => {
                        assert!(path.ends_with("/product.v1.ProjectService/CreateProject"));
                        created_req_body = serde_json::from_str::<serde_json::Value>(&body).ok();
                        write_http_json(&mut sock, "200 OK", &json!({ "project": { "id": "proj-created-beluga", "name": "beluga-claw", "workspacePaths": ["D:/Users/Desktop/home/code/coding_space"] } })).await;
                    }
                    2 => {
                        assert!(path.ends_with("/product.v1.ConversationService/CreateConversation"));
                        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
                        conv_project_id = parsed["projectId"].as_str().map(ToString::to_string);
                        write_http_json(&mut sock, "200 OK", &json!({ "conversation": { "id": "conv-created-1", "projectId": "proj-created-beluga", "state": { "runState": "RUN_STATE_RUNNING", "summary": "" } } })).await;
                    }
                    _ => {
                        write_http_json(&mut sock, "200 OK", &json!({ "conversation": { "id": "conv-created-1", "projectId": "proj-created-beluga", "state": { "runState": "RUN_STATE_IDLE", "summary": "Created proj done" } } })).await;
                    }
                }
            }
            (created_req_body, conv_project_id)
        });

        let adapter = AntigravityConversationAdapter::with_endpoint(
            format!("http://{addr}"), "csrf-create", Some("proj-lokiro".to_string()),
        ).with_host_workspace_root(&host_root).with_auto_resolve_project(true).with_poll_interval(Duration::from_millis(10));

        let task = sample_task("t-create-proj", vec!["src/**"], IsolationMode::GitWorktree);
        let mut ctx = sample_ctx(beluga_root.clone(), task);
        ctx.metadata = json!({ "workspace_name": "beluga-claw" });
        let (tx, _rx) = mpsc::channel(16);
        let outcome = adapter.execute(ctx, tx).await.unwrap();
        let raw = outcome.raw_output.unwrap();
        assert_eq!(raw["project_id"], "proj-created-beluga");
        assert_eq!(raw["project_resolution_source"], "ls_project_created");
        assert_eq!(raw["project_mismatch"], false);

        let (create_req, conv_pid) = srv.await.unwrap();
        assert_eq!(create_req.unwrap()["name"], "beluga-claw");
        assert_eq!(conv_pid.as_deref(), Some("proj-created-beluga"));
    }
}

#[tokio::test]
async fn antigravity_conversation_cross_workspace_guard_and_response_mismatch_detection() {

    let host_root = PathBuf::from(r"D:\Users\Desktop\home\code\coding_space\lokiro");
    let beluga_root = PathBuf::from(r"D:\Users\Desktop\home\code\coding_space");

    // 1a. Default cross-workspace fallback when LS endpoints return 404/Unimplemented creates
    //     a standalone `outside-of-project` conversation (omitting `projectId`) so custom local
    //     repos work without polluting the host project.
    {
        let (listener, addr) = bind_mock().await;
        let srv = tokio::spawn(async move {
            let mut called = Vec::new();
            // Expect: ProjectService/ListProjects (404), ConversationService/ListProjects (404),
            // ConversationService/ListConversations (404), ProjectService/CreateProject (404),
            // CreateConversation (200), GetConversation (200)
            for _ in 0..4 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (path, _body) = read_http_request(&mut sock).await;
                called.push(path);
                write_http_json(&mut sock, "404 Not Found", &json!({ "code": "unimplemented", "message": "not implemented" })).await;
            }
            let create_conv_body: Option<serde_json::Value> = {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (path, body) = read_http_request(&mut sock).await;
                called.push(path);
                let parsed = Some(serde_json::from_str(&body).unwrap());
                write_http_json(&mut sock, "200 OK", &json!({ "conversation": { "id": "conv-standalone-1", "metadata": { "projectId": "outside-of-project" }, "state": { "runState": "RUN_STATE_RUNNING", "summary": "" } } })).await;
                parsed
            };
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (path, _body) = read_http_request(&mut sock).await;
                called.push(path);
                write_http_json(
                    &mut sock, "200 OK", &json!({ "conversation": { "id": "conv-standalone-1", "metadata": { "projectId": "outside-of-project" }, "state": { "runState": "RUN_STATE_IDLE", "summary": "Standalone beluga task done" } } }),
                ).await;
            }
            (called, create_conv_body)
        });

        let adapter = AntigravityConversationAdapter::with_endpoint(
            format!("http://{addr}"), "csrf-standalone", Some("proj-lokiro-host".to_string()),
        ).with_host_workspace_root(&host_root).with_auto_resolve_project(true).with_poll_interval(Duration::from_millis(10));

        let task = sample_task("t-standalone-auto", vec!["src/**"], IsolationMode::GitWorktree);
        let ctx = sample_ctx(beluga_root.clone(), task);
        let (tx, _rx) = mpsc::channel(16);
        let outcome = adapter.execute(ctx, tx).await.expect("custom cross-workspace should fall back to standalone outside-of-project");
        let raw = outcome.raw_output.unwrap();
        assert_eq!(raw["project_resolution_source"], "standalone_outside_project");
        assert!(raw.get("project_id").is_none_or(serde_json::Value::is_null), "raw={raw}");
        assert_eq!(raw["returned_project_id"], "outside-of-project");
        assert_eq!(raw["project_mismatch"], false);

        let (called, create_conv_body) = srv.await.unwrap();
        let body = create_conv_body.expect("CreateConversation must be called");
        assert!(body.get("projectId").is_none(), "CreateConversation must omit projectId for standalone mode: {body}");
        assert!(called.iter().any(|p| p.contains("CreateConversation")));
    }

    // 1b. Explicit `antigravity_project_id: "outside-of-project"` bypasses discovery RPCs and omits `projectId`.
    {
        let (listener, addr) = bind_mock().await;
        let srv = tokio::spawn(async move {
            let mut create_conv_body: Option<serde_json::Value> = None;
            for i in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (_path, body) = read_http_request(&mut sock).await;
                if i == 0 {
                    create_conv_body = Some(serde_json::from_str(&body).unwrap());
                    write_http_json(&mut sock, "200 OK", &json!({ "conversation": { "id": "conv-standalone-explicit", "metadata": { "projectId": "outside-of-project" }, "state": { "runState": "RUN_STATE_RUNNING", "summary": "" } } })).await;
                } else {
                    write_http_json(
                        &mut sock, "200 OK", &json!({ "conversation": { "id": "conv-standalone-explicit", "metadata": { "projectId": "outside-of-project" }, "state": { "runState": "RUN_STATE_IDLE", "summary": "Explicit standalone ok" } } }),
                    ).await;
                }
            }
            create_conv_body
        });

        let adapter = AntigravityConversationAdapter::with_endpoint(
            format!("http://{addr}"), "csrf-standalone-explicit", Some("proj-lokiro-host".to_string()),
        ).with_host_workspace_root(&host_root).with_auto_resolve_project(true).with_poll_interval(Duration::from_millis(10));

        let task = sample_task("t-standalone-explicit", vec!["src/**"], IsolationMode::GitWorktree);
        let mut ctx = sample_ctx(beluga_root.clone(), task);
        ctx.metadata = json!({ "antigravity_project_id": "outside-of-project" });
        let (tx, _rx) = mpsc::channel(16);
        let outcome = adapter.execute(ctx, tx).await.unwrap();
        let raw = outcome.raw_output.unwrap();
        assert_eq!(raw["project_resolution_source"], "standalone_binding");
        assert!(raw.get("project_id").is_none_or(serde_json::Value::is_null), "raw={raw}");
        assert_eq!(raw["project_mismatch"], false);

        let body = srv.await.unwrap().unwrap();
        assert!(body.get("projectId").is_none(), "body={body}");
    }

    // 1c. Strict guard (`with_require_bound_project(true)`) refuses fallback when LS endpoints return 404.
    {
        let (listener, addr) = bind_mock().await;
        let srv = tokio::spawn(async move {
            let mut called = Vec::new();
            for _ in 0..4 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (path, _body) = read_http_request(&mut sock).await;
                called.push(path);
                write_http_json(&mut sock, "404 Not Found", &json!({ "code": "unimplemented", "message": "not implemented" })).await;
            }
            called
        });

        let adapter = AntigravityConversationAdapter::with_endpoint(
            format!("http://{addr}"), "csrf-guard", Some("proj-lokiro-host".to_string()),
        ).with_host_workspace_root(&host_root).with_auto_resolve_project(true).with_require_bound_project(true).with_poll_interval(Duration::from_millis(10));

        let task = sample_task("t-guard", vec!["src/**"], IsolationMode::GitWorktree);
        let ctx = sample_ctx(beluga_root.clone(), task);
        let (tx, _rx) = mpsc::channel(16);
        let err = adapter.execute(ctx, tx).await.expect_err("strict require_bound_project must refuse host fallback");
        let msg = err.to_string();
        assert!(msg.contains("D:/Users/Desktop/home/code/coding_space"), "err={msg}");
        assert!(msg.contains("D:/Users/Desktop/home/code/coding_space/lokiro"), "err={msg}");
        assert!(msg.contains("proj-lokiro-host"), "err={msg}");
        assert!(msg.contains("antigravity_project_id"), "err={msg}");

        let called = srv.await.unwrap();
        assert!(!called.iter().any(|p| p.contains("CreateConversation")), "must never call CreateConversation with mismatched host project: {called:?}");
    }

    // 2. Response projectId mismatch emits Progress warning and sets raw_output["project_mismatch"] = true.
    {
        let (listener, addr) = bind_mock().await;
        let srv = tokio::spawn(async move {
            for i in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (_path, _body) = read_http_request(&mut sock).await;
                if i == 0 {
                    write_http_json(&mut sock, "200 OK", &json!({ "conversation": { "id": "conv-mismatch-1", "projectId": "proj-lokiro-host", "state": { "runState": "RUN_STATE_RUNNING", "summary": "" } } })).await;
                } else {
                    write_http_json(&mut sock, "200 OK", &json!({ "conversation": { "id": "conv-mismatch-1", "projectId": "proj-lokiro-host", "state": { "runState": "RUN_STATE_IDLE", "summary": "Done wrong proj" } } })).await;
                }
            }
        });

        let adapter = AntigravityConversationAdapter::with_endpoint(
            format!("http://{addr}"), "csrf-mismatch", Some("proj-lokiro-host".to_string()),
        ).with_host_workspace_root(&host_root).with_poll_interval(Duration::from_millis(10));

        let task = sample_task("t-mismatch", vec!["src/**"], IsolationMode::GitWorktree);
        let mut ctx = sample_ctx(beluga_root.clone(), task);
        ctx.metadata = json!({ "antigravity_project_id": "proj-beluga-expected" });
        let (tx, mut rx) = mpsc::channel(32);
        let outcome = adapter.execute(ctx, tx).await.unwrap();
        let raw = outcome.raw_output.unwrap();
        assert_eq!(raw["project_id"], "proj-beluga-expected");
        assert_eq!(raw["returned_project_id"], "proj-lokiro-host");
        assert_eq!(raw["project_mismatch"], true);

        let mut saw_warning = false;
        while let Ok(evt) = rx.try_recv() {
            if let AdapterEvent::Progress { message, .. } = evt
                && message.contains("Warning:")
                && message.contains("proj-lokiro-host")
                && message.contains("proj-beluga-expected")
            { saw_warning = true; }
        }
        assert!(saw_warning, "expected mismatch warning Progress event");
        srv.await.unwrap();
    }
}

#[tokio::test]
async fn worktree_checkpoint_adopt_and_describe_resume_state_preserve_prior_progress() {
    let temp = TempDirGuard::new("lokiro-wt-resume");
    let repo = &temp.path;

    run_git_cmd(repo, &["init", "-b", "main"]).await;
    run_git_cmd(repo, &["config", "user.name", "Lokiro Test"]).await;
    run_git_cmd(repo, &["config", "user.email", "lokiro-test@example.com"]).await;
    std::fs::write(repo.join("base.txt"), "v1\n").unwrap();
    run_git_cmd(repo, &["add", "base.txt"]).await;
    run_git_cmd(repo, &["commit", "-m", "initial"]).await;

    let mgr = WorktreeManager::new();

    // Run 1 creates a worktree, makes one committed change and one uncommitted+untracked change.
    let wt1 = mgr.create_worktree(repo, "run-1111aaaa", "task-deadbeef", Some("main")).await.expect("wt1");
    std::fs::write(wt1.worktree_path.join("step1.txt"), "committed progress\n").unwrap();
    let c1 = mgr.checkpoint_worktree_changes(&wt1.worktree_path, "lokiro(checkpoint): step1 committed").await.expect("checkpoint 1");
    assert!(c1.is_some());
    // Clean tree returns None
    let c_clean = mgr.checkpoint_worktree_changes(&wt1.worktree_path, "noop").await.expect("clean checkpoint");
    assert!(c_clean.is_none());

    // Simulate stalled run leaving uncommitted tracked + untracked edits.
    std::fs::write(wt1.worktree_path.join("base.txt"), "v1\npartial edit from run 1\n").unwrap();
    std::fs::write(wt1.worktree_path.join("untracked_wip.txt"), "wip buffer\n").unwrap();

    // Run 2 adopts Run 1's worktree/branch: uncommitted edits are checkpointed and carried into Run 2's branch.
    let (wt2, resumed) = mgr
        .adopt_or_create_worktree(repo, "run-2222bbbb", "task-deadbeef", Some(&wt1.worktree_path), Some(&wt1.branch), Some("main"))
        .await
        .expect("adopt_or_create_worktree");
    assert!(resumed, "expected resumed_from_prior = true");
    assert_eq!(wt2.branch, "lokiro/run-2222/task-dea");
    assert_eq!(std::fs::read_to_string(wt2.worktree_path.join("step1.txt")).unwrap(), "committed progress\n");
    assert_eq!(std::fs::read_to_string(wt2.worktree_path.join("base.txt")).unwrap(), "v1\npartial edit from run 1\n");
    assert_eq!(std::fs::read_to_string(wt2.worktree_path.join("untracked_wip.txt")).unwrap(), "wip buffer\n");

    // Verify describe_resume_state captures commits ahead, commit subjects, changed files, and diff stat.
    std::fs::write(wt2.worktree_path.join("run2_extra.txt"), "fresh run 2 file\n").unwrap();
    let resume_state: WorktreeResumeState = mgr.describe_resume_state(&wt2.worktree_path, "main").await.expect("describe_resume_state");
    assert_eq!(resume_state.branch.as_deref(), Some("lokiro/run-2222/task-dea"));
    assert!(resume_state.head_sha.is_some());
    assert_eq!(resume_state.target_branch, "main");
    assert_eq!(resume_state.commits_ahead, 2);
    assert!(resume_state.recent_commit_subjects.iter().any(|s| s.contains("step1 committed")));
    assert!(resume_state.recent_commit_subjects.iter().any(|s| s.contains("lokiro(checkpoint)")));
    assert!(resume_state.changed_files.contains(&"step1.txt".to_string()));
    assert!(resume_state.changed_files.contains(&"base.txt".to_string()));
    assert!(resume_state.changed_files.contains(&"untracked_wip.txt".to_string()));
    assert!(resume_state.changed_files.contains(&"run2_extra.txt".to_string()));
    assert!(resume_state.diff_stat.contains("base.txt"));
    assert!(resume_state.diff_stat.contains("run2_extra.txt"));
    assert!(resume_state.has_uncommitted_changes);

    // Fallback cleanly to base_ref when no prior worktree/branch exists.
    let (wt3, resumed_missing) = mgr
        .adopt_or_create_worktree(repo, "run-3333cccc", "task-new00001", None, Some("lokiro/missing/branch"), Some("main"))
        .await
        .expect("fallback create");
    assert!(!resumed_missing);
    assert_eq!(std::fs::read_to_string(wt3.worktree_path.join("base.txt")).unwrap(), "v1\n");

    // Recreating a worktree after stale directory deletion & existing branch succeeds cleanly.
    std::fs::remove_dir_all(&wt3.worktree_path).unwrap();
    let wt3_recreated = mgr.create_worktree(repo, "run-3333cccc", "task-new00001", Some("main")).await.expect("recreate after stale dir");
    assert_eq!(wt3_recreated.branch, wt3.branch);
    assert!(wt3_recreated.worktree_path.exists());

    let _ = mgr.cleanup_run_worktrees(repo, "run-1111aaaa").await;
    let _ = mgr.cleanup_run_worktrees(repo, "run-2222bbbb").await;
    let _ = mgr.cleanup_run_worktrees(repo, "run-3333cccc").await;
}

#[tokio::test]
async fn antigravity_conversation_stall_timeout_breaks_frozen_running_polls() {
    let (addr, _srv) = spawn_http_json_mock(None, |i, _req| async move {
        if i == 0 {
            ("200 OK", json!({ "conversation": { "id": "conv-stall-1", "state": { "runState": "RUN_STATE_RUNNING", "updateTime": "2026-12-01T00:00:00Z", "summary": "Working..." } } }))
        } else {
            // Frozen identical RUN_STATE_RUNNING response forever.
            ("200 OK", json!({ "conversation": { "id": "conv-stall-1", "state": { "runState": "RUN_STATE_RUNNING", "updateTime": "2026-12-01T00:00:00Z", "summary": "Working..." } } }))
        }
    }).await;

    let adapter = AntigravityConversationAdapter::with_endpoint(format!("http://{addr}"), "csrf-stall", None)
        .with_poll_interval(Duration::from_millis(15))
        .with_stall_timeout(Duration::from_millis(75));

    let task = sample_task("t-stall", vec!["src/**"], IsolationMode::ReadOnly);
    let ctx = sample_ctx(PathBuf::from("."), task);
    let (tx, _rx) = mpsc::channel(32);

    let err = adapter.execute(ctx, tx).await.expect_err("frozen RUN_STATE_RUNNING must hit stall timeout");
    let msg = err.to_string();
    assert!(msg.contains("conv-stall-1"), "expected conversation_id in stall error, got: {msg}");
    assert!(msg.contains("stalled"), "expected stall reason in error, got: {msg}");
}

#[tokio::test]
async fn antigravity_conversation_resume_reattaches_running_continues_idle_and_falls_back_with_transcript() {
    // 1. SessionContinuation::Resume on RUN_STATE_RUNNING re-attaches without calling CreateConversation.
    {
        let (listener, addr) = bind_mock().await;
        let srv = tokio::spawn(async move {
            let mut paths = Vec::new();
            for i in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (path, _body) = read_http_request(&mut sock).await;
                paths.push(path);
                if i == 0 {
                    write_http_json(&mut sock, "200 OK", &json!({ "conversation": { "id": "conv-running-prev", "state": { "runState": "RUN_STATE_RUNNING", "updateTime": "2026-12-01T00:00:01Z", "summary": "Still working" } } })).await;
                } else {
                    write_http_json(&mut sock, "200 OK", &json!({ "conversation": { "id": "conv-running-prev", "state": { "runState": "RUN_STATE_IDLE", "updateTime": "2026-12-01T00:00:05Z", "summary": "Finished reattached run" } } })).await;
                }
            }
            paths
        });

        let adapter = AntigravityConversationAdapter::with_endpoint(format!("http://{addr}"), "csrf-resume-1", None)
            .with_poll_interval(Duration::from_millis(10));
        let task = sample_task("t-resume-running", vec!["src/**"], IsolationMode::GitWorktree);
        let mut ctx = sample_ctx(PathBuf::from("."), task);
        ctx.session_continuation = Some(SessionContinuation::Resume { session_id: "conv-running-prev".to_string() });
        let (tx, _rx) = mpsc::channel(32);

        let outcome = adapter.execute(ctx, tx).await.expect("reattach running conversation");
        assert_eq!(outcome.summary, "Finished reattached run");
        assert_eq!(outcome.raw_output.as_ref().unwrap()["conversation_id"], "conv-running-prev");

        let paths = srv.await.unwrap();
        assert_eq!(paths.len(), 2);
        assert!(paths.iter().all(|p| p.ends_with("/GetConversation")), "must only call GetConversation, got: {paths:?}");
    }

    // 2. SessionContinuation::Resume on RUN_STATE_IDLE starts a continuation via CreateConversation enriched with fallback_full_prompt + prior transcript excerpt (never probing undocumented RPCs).
    {
        let brain = TempDirGuard::new("lokiro-brain-resume");
        let log_dir = brain.path.join("conv-unimpl-prev").join(".system_generated").join("logs");
        std::fs::create_dir_all(&log_dir).unwrap();
        std::fs::write(
            log_dir.join("transcript.jsonl"),
            "{\"type\":\"PLANNER_RESPONSE\",\"role\":\"assistant\",\"text\":\"Implemented step A and verified module X; remaining: step B.\"}\n",
        ).unwrap();

        let (listener, addr) = bind_mock().await;
        let srv = tokio::spawn(async move {
            let mut paths = Vec::new();
            let mut create_prompt = None;
            // GetConversation -> CreateConversation -> GetConversation
            for i in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (path, body) = read_http_request(&mut sock).await;
                paths.push(path);
                match i {
                    0 => {
                        write_http_json(&mut sock, "200 OK", &json!({ "conversation": { "id": "conv-unimpl-prev", "state": { "runState": "RUN_STATE_IDLE", "summary": "Turn 1 done" } } })).await;
                    }
                    1 => {
                        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
                        create_prompt = parsed["prompt"][0]["text"].as_str().map(ToString::to_string);
                        write_http_json(&mut sock, "200 OK", &json!({ "conversation": { "id": "conv-fallback-new", "state": { "runState": "RUN_STATE_RUNNING", "summary": "" } } })).await;
                    }
                    _ => {
                        write_http_json(&mut sock, "200 OK", &json!({ "conversation": { "id": "conv-fallback-new", "state": { "runState": "RUN_STATE_IDLE", "summary": "Fallback succeeded" } } })).await;
                    }
                }
            }
            (paths, create_prompt)
        });

        let adapter = AntigravityConversationAdapter::with_endpoint(format!("http://{addr}"), "csrf-resume-3", None)
            .with_brain_dir(&brain.path)
            .with_poll_interval(Duration::from_millis(10));
        let task = sample_task("t-resume-fallback", vec!["src/**"], IsolationMode::GitWorktree);
        let mut ctx = sample_ctx(PathBuf::from("."), task);
        ctx.prompt = "Short follow-up prompt".to_string();
        ctx.metadata = json!({ "fallback_full_prompt": "Full task specification for fallback execution" });
        ctx.session_continuation = Some(SessionContinuation::Resume { session_id: "conv-unimpl-prev".to_string() });
        let (tx, _rx) = mpsc::channel(32);

        let outcome = adapter.execute(ctx, tx).await.expect("fallback CreateConversation");
        assert_eq!(outcome.summary, "Fallback succeeded");
        assert_eq!(outcome.raw_output.as_ref().unwrap()["conversation_id"], "conv-fallback-new");

        let (paths, create_prompt) = srv.await.unwrap();
        assert_eq!(paths.len(), 3, "expected GetConversation -> CreateConversation -> GetConversation, got: {paths:?}");
        assert!(paths[0].ends_with("/GetConversation"));
        assert!(paths[1].ends_with("/CreateConversation"));
        assert!(paths[2].ends_with("/GetConversation"));
        assert!(!paths.iter().any(|p| p.ends_with("/SendMessage")), "must not probe undocumented SendMessage: {paths:?}");
        let prompt_str = create_prompt.expect("CreateConversation prompt");
        assert!(prompt_str.contains("Full task specification for fallback execution"), "prompt={prompt_str}");
        assert!(prompt_str.contains("Implemented step A and verified module X; remaining: step B."), "prompt={prompt_str}");
        assert!(prompt_str.contains("conv-unimpl-prev"), "prompt={prompt_str}");
    }
}

#[tokio::test]
async fn local_project_discovery_parses_antigravity_and_codex_sources_and_codex_binding_runs_standalone() {
    use lokiro_runtime::{
        LocalProjectDiscoveryPaths, discover_local_antigravity_projects,
        discover_local_codex_projects, discover_local_projects, parse_codex_config_toml_projects,
    };

    let tmp = TempDirGuard::new("lokiro-local-discovery");
    let ag_projects_dir = tmp.path.join(".gemini").join("config").join("projects");
    let ag_data_dir = tmp.path.join(".gemini").join("antigravity");
    let codex_home = tmp.path.join(".codex");
    std::fs::create_dir_all(&ag_projects_dir).unwrap();
    std::fs::create_dir_all(&ag_data_dir).unwrap();
    std::fs::create_dir_all(&codex_home).unwrap();

    // Antigravity config/projects/*.json
    std::fs::write(
        ag_projects_dir.join("proj-beluga.json"),
        json!({
            "id": "proj-beluga",
            "name": "beluga-claw",
            "projectResources": {
                "resources": [{
                    "gitFolder": {
                        "folderUri": "file:///d%3A/Users/Desktop/home/code/coding_space/beluga-claw",
                        "defaultBranch": "main"
                    }
                }]
            }
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        ag_projects_dir.join("proj-xinliqiu.json"),
        json!({
            "id": "proj-xinliqiu",
            "name": "心力球",
            "projectResources": {
                "resources": [{
                    "folderUri": "file:///d%3A/Users/Desktop/home/code/coding_space/%E5%BF%83%E5%8A%9B%E7%90%83"
                }]
            }
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        ag_projects_dir.join("sidecar.json"),
        json!({
            "id": "proj-sidecar",
            "name": "swarm/swarm_board",
            "projectResources": {},
            "sidecar": { "sidecarId": "swarm/swarm_board" }
        })
        .to_string(),
    )
    .unwrap();

    // Antigravity conversation_summaries.db
    let ag_db_path = ag_data_dir.join("conversation_summaries.db");
    {
        let opts = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&ag_db_path)
            .create_if_missing(true);
        let pool = sqlx::SqlitePool::connect_with(opts).await.unwrap();
        sqlx::query(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL,
                workspace_uris TEXT NOT NULL,
                last_modified_time TEXT NOT NULL
            )",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO conversation_summaries VALUES ('c1', 'proj-db-only', '[\"file:///d%3A/Users/Desktop/home/code/coding_space/db-repo\"]', '2026-12-01')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO conversation_summaries VALUES ('c2', 'proj-beluga', '[\"file:///D:/Users/80379121/.gemini/antigravity/worktrees/abc/swarm-1\"]', '2026-12-01')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO conversation_summaries VALUES ('c3', 'outside-of-project', '', '2026-12-01')")
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
    }

    // Codex state_5.sqlite
    let codex_db_path = codex_home.join("state_5.sqlite");
    {
        let opts = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&codex_db_path)
            .create_if_missing(true);
        let pool = sqlx::SqlitePool::connect_with(opts).await.unwrap();
        sqlx::query("CREATE TABLE projects (id TEXT PRIMARY KEY, name TEXT NOT NULL, position INTEGER NOT NULL)").execute(&pool).await.unwrap();
        sqlx::query("CREATE TABLE project_roots (project_id TEXT NOT NULL, position INTEGER NOT NULL, path TEXT NOT NULL)").execute(&pool).await.unwrap();
        sqlx::query("CREATE TABLE project_idempotency_keys (key TEXT PRIMARY KEY, project_id TEXT NOT NULL)").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO projects VALUES ('codex-mario-canonical', 'mario', 0)").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO project_roots VALUES ('codex-mario-canonical', 0, 'D:\\Users\\Desktop\\home\\code\\coding_space\\mario')").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO project_idempotency_keys VALUES ('legacy-mario-id', 'codex-mario-canonical')").execute(&pool).await.unwrap();
        pool.close().await;
    }

    // Codex .codex-global-state.json
    std::fs::write(
        codex_home.join(".codex-global-state.json"),
        json!({
            "local-projects": {
                "legacy-mario-id": {
                    "id": "legacy-mario-id",
                    "name": "mario",
                    "rootPaths": ["D:\\Users\\Desktop\\home\\code\\coding_space\\mario"]
                },
                "codex-dsh-id": {
                    "id": "codex-dsh-id",
                    "name": "dsh-knowledge-base",
                    "rootPaths": ["D:\\Users\\Desktop\\home\\code\\coding_space\\dsh-knowledge-base"]
                }
            },
            "electron-owner-value:electron-saved-workspace-roots:user1": [
                "D:\\Users\\Desktop\\home\\code\\ColorOSMobileAgent",
                "D:\\Users\\80379121\\Documents\\Codex\\2026-08-24\\new-chat"
            ],
            "remote-projects": [
                {
                    "id": "remote-1",
                    "hostId": "remote-ssh-discovered:starcli-lokinko",
                    "label": "starcli-research",
                    "remotePath": "/home/notebook/code/group/topo/80379121/research"
                }
            ]
        })
        .to_string(),
    )
    .unwrap();

    // Codex config.toml
    let toml_text = r#"
[projects.'d:\users\desktop\home\code\coding_space\photo-agents']
trust_level = "trusted"

[projects."D:\\Users\\Desktop\\home\\code\\coding_space\\mario"]
trust_level = "trusted"

[projects.'d:\users\80379121\documents\codex\2026-08-24\new-chat']
trust_level = "trusted"
"#;
    std::fs::write(codex_home.join("config.toml"), toml_text).unwrap();

    let parsed_toml = parse_codex_config_toml_projects(toml_text);
    assert_eq!(parsed_toml.len(), 2);
    assert!(parsed_toml.iter().any(|p| p.ends_with("/photo-agents")));
    assert!(parsed_toml.iter().any(|p| p.ends_with("/mario")));

    let paths = LocalProjectDiscoveryPaths {
        antigravity_projects_dirs: vec![ag_projects_dir],
        antigravity_summaries_dbs: vec![ag_db_path],
        codex_homes: vec![codex_home],
    };

    let ag = discover_local_antigravity_projects(&paths).await;
    assert_eq!(ag.len(), 3, "expected beluga, xinliqiu, db-only (skipping sidecar & outside-of-project): {ag:?}");
    let beluga = ag.iter().find(|p| p.id == "proj-beluga").unwrap();
    assert_eq!(beluga.workspace_paths, vec!["D:/Users/Desktop/home/code/coding_space/beluga-claw"]);
    let xinliqiu = ag.iter().find(|p| p.id == "proj-xinliqiu").unwrap();
    assert_eq!(xinliqiu.workspace_paths, vec!["D:/Users/Desktop/home/code/coding_space/心力球"]);

    let codex = discover_local_codex_projects(&paths).await;
    // Expected: mario (deduped across sqlite/global-state/config.toml), dsh-knowledge-base, ColorOSMobileAgent, remote-1, photo-agents
    assert_eq!(codex.len(), 5, "codex={codex:?}");
    assert_eq!(codex.iter().filter(|p| p.name.eq_ignore_ascii_case("mario")).count(), 1);
    assert!(codex.iter().any(|p| p.id == "codex:codex-mario-canonical"));
    assert!(codex.iter().any(|p| p.id == "codex:codex-dsh-id"));
    assert!(codex.iter().any(|p| p.name == "ColorOSMobileAgent"));
    assert!(codex.iter().any(|p| p.name == "photo-agents"));
    let remote = codex.iter().find(|p| p.id == "codex:remote:remote-1").unwrap();
    assert_eq!(remote.remote_host.as_deref(), Some("starcli-lokinko"));

    let combined = discover_local_projects(&paths).await;
    assert_eq!(combined.len(), 8);

    // AntigravityConversationAdapter must never forward a codex:... ID to Antigravity LS
    let adapter = AntigravityConversationAdapter::with_endpoint("http://127.0.0.1:1", "csrf", Some("proj-host".into()))
        .with_host_workspace_root(r"D:\Users\Desktop\home\code\coding_space\lokiro")
        .with_auto_resolve_project(false);
    let res = adapter
        .resolve_project_for_workspace(
            std::path::Path::new(r"D:\Users\Desktop\home\code\coding_space\dsh-knowledge-base"),
            Some("dsh-knowledge-base"),
            &json!({ "antigravity_project_id": "codex:codex-dsh-id" }),
        )
        .await
        .unwrap();
    assert_eq!(res.source, "codex_binding_standalone");
    assert!(res.project_id.is_none());
}

#[tokio::test]
async fn worktree_fast_lifecycle_packed_refs_resume_idempotent_merge_and_cleanup() {
    use lokiro_runtime::{MergeWorktreeOutcome, WorktreeManager};

    let tmp = TempDirGuard::new("lokiro-wt-fast-lifecycle");
    let repo = &tmp.path;

    // Initialize repo with explicit user config and main branch.
    let run_git_sync = |cwd: &std::path::Path, args: &[&str]| {
        let out = std::process::Command::new(lokiro_runtime::resolve_git_binary())
            .args(args)
            .current_dir(cwd)
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: {} {}",
            args,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };

    run_git_sync(repo, &["init", "-b", "main"]);
    run_git_sync(repo, &["config", "user.name", "Test Author"]);
    run_git_sync(repo, &["config", "user.email", "test@lokiro.local"]);
    std::fs::write(repo.join("base.txt"), "hello\n").unwrap();
    run_git_sync(repo, &["add", "-A"]);
    run_git_sync(repo, &["commit", "-m", "init"]);

    let mgr = WorktreeManager::new();
    let wt1 = mgr.create_worktree(repo, "run-fast-0001", "task-fast-0001", Some("main")).await.unwrap();
    assert!(wt1.worktree_path.exists());

    // Modify tracked file + add untracked file -> parallel capture_diff_summary sees both.
    std::fs::write(wt1.worktree_path.join("base.txt"), "hello\nworld\n").unwrap();
    std::fs::write(wt1.worktree_path.join("added.txt"), "new content\n").unwrap();
    let diff = mgr.capture_diff_summary(&wt1.worktree_path).await.unwrap();
    assert!(diff.changed_files.contains(&"base.txt".to_string()));
    assert!(diff.changed_files.contains(&"added.txt".to_string()));
    assert!(diff.stat.contains("base.txt"));
    assert!(diff.stat.contains("added.txt"));
    assert!(diff.patch.contains("+world"));
    assert!(diff.patch.contains("+new content"));

    // Commit uses single `git config --get-regexp` + fast local HEAD SHA resolution.
    let committed_sha = mgr
        .commit_worktree_changes(&wt1.worktree_path, "feat: fast commit")
        .await
        .unwrap()
        .expect("commit sha");
    let git_head_sha = run_git_sync(&wt1.worktree_path, &["rev-parse", "--verify", "HEAD"]);
    assert_eq!(committed_sha, git_head_sha);

    // Add an uncommitted untracked file and verify describe_resume_state captures both committed & uncommitted work.
    std::fs::write(wt1.worktree_path.join("scratch.txt"), "wip\n").unwrap();
    let resume_state = mgr.describe_resume_state(&wt1.worktree_path, "main").await.unwrap();
    assert_eq!(resume_state.branch.as_deref(), Some(wt1.branch.as_str()));
    assert_eq!(resume_state.head_sha.as_deref(), Some(committed_sha.as_str()));
    assert_eq!(resume_state.commits_ahead, 1);
    assert_eq!(resume_state.recent_commit_subjects, vec!["feat: fast commit"]);
    assert!(resume_state.has_uncommitted_changes);
    assert!(resume_state.changed_files.contains(&"scratch.txt".to_string()));
    assert!(resume_state.changed_files.contains(&"added.txt".to_string()));
    std::fs::remove_file(wt1.worktree_path.join("scratch.txt")).unwrap();

    // Pack refs to exercise packed-refs detection in local_branch_ref_exists & cleanup_worktree.
    run_git_sync(repo, &["pack-refs", "--all"]);

    // Merge once -> Merged with merged_files; merge a second time -> idempotent fast path via single merge-base.
    let first_merge = mgr.merge_worktree_to_base_detailed(repo, &wt1.branch, "main").await.unwrap();
    let first_merge_sha = match first_merge {
        MergeWorktreeOutcome::Merged { merge_sha, merged_files, branch_head_sha } => {
            assert!(merged_files.contains(&"base.txt".to_string()));
            assert!(merged_files.contains(&"added.txt".to_string()));
            assert_eq!(branch_head_sha.as_deref(), Some(committed_sha.as_str()));
            merge_sha
        }
        MergeWorktreeOutcome::Conflict(c) => panic!("unexpected merge conflict: {c:?}"),
    };
    let second_merge = mgr.merge_worktree_to_base_detailed(repo, &wt1.branch, "main").await.unwrap();
    match second_merge {
        MergeWorktreeOutcome::Merged { merge_sha, merged_files, branch_head_sha } => {
            assert_eq!(merge_sha, first_merge_sha);
            assert!(merged_files.is_empty());
            assert_eq!(branch_head_sha.as_deref(), Some(committed_sha.as_str()));
        }
        MergeWorktreeOutcome::Conflict(c) => panic!("unexpected idempotent merge conflict: {c:?}"),
    }

    // Cleanup removes worktree and packed branch cleanly.
    mgr.cleanup_worktree(repo, &wt1.worktree_path, Some(&wt1.branch)).await.unwrap();
    assert!(!wt1.worktree_path.exists());
    let branch_list = run_git_sync(repo, &["branch", "--list", &wt1.branch]);
    assert!(branch_list.is_empty(), "expected branch deleted, got: {branch_list}");

    // Verify on-demand prune fallback: create a worktree, delete its directory manually leaving a stale
    // .git/worktrees registration, then recreate with the same run/task IDs.
    let wt2 = mgr.create_worktree(repo, "run-stale-0002", "task-stale-0002", Some("main")).await.unwrap();
    std::fs::remove_dir_all(&wt2.worktree_path).unwrap();
    let wt2_recreated = mgr.create_worktree(repo, "run-stale-0002", "task-stale-0002", Some("main")).await.unwrap();
    assert!(wt2_recreated.worktree_path.exists());
    mgr.cleanup_worktree(repo, &wt2_recreated.worktree_path, Some(&wt2_recreated.branch)).await.unwrap();
}

#[tokio::test]
async fn write_mcp_config_is_idempotent_and_skips_overwrite_when_unchanged() {
    let tmp = TempDirGuard::new("lokiro-mcp-idempotent");
    let agents_dir = tmp.path.join(".agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    let config_path = agents_dir.join("mcp_config.json");

    // Pre-populate compact JSON with matching lokiro.serverUrl and a sibling server.
    let compact = r#"{"mcpServers":{"lokiro":{"serverUrl":"http://127.0.0.1:7420/mcp"},"sibling":{"serverUrl":"http://127.0.0.1:9999/mcp"}}}"#;
    std::fs::write(&config_path, compact).unwrap();
    let mtime_before = std::fs::metadata(&config_path).unwrap().modified().unwrap();

    tokio::time::sleep(Duration::from_millis(30)).await;
    let returned = AntigravityConnector::write_mcp_config(&tmp.path, 7420).await.unwrap();
    assert_eq!(returned, config_path);

    // Compact formatting and mtime must remain untouched, proving disk overwrite was skipped.
    let after_same = std::fs::read_to_string(&config_path).unwrap();
    let mtime_after_same = std::fs::metadata(&config_path).unwrap().modified().unwrap();
    assert_eq!(after_same, compact);
    assert_eq!(mtime_after_same, mtime_before);

    // Changing port must rewrite and preserve sibling server.
    AntigravityConnector::write_mcp_config(&tmp.path, 7421).await.unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    assert_eq!(parsed["mcpServers"]["lokiro"]["serverUrl"], "http://127.0.0.1:7421/mcp");
    assert_eq!(parsed["mcpServers"]["sibling"]["serverUrl"], "http://127.0.0.1:9999/mcp");
}

static ENV_PATH_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn find_binary_in_path_caches_and_invalidates_on_path_change() {
    use lokiro_runtime::find_binary_in_path;

    let _guard = ENV_PATH_TEST_LOCK.lock().unwrap();

    struct PathRestoreGuard(Option<std::ffi::OsString>);
    impl Drop for PathRestoreGuard {
        fn drop(&mut self) {
            unsafe {
                match self.0.as_ref() {
                    Some(prev) => std::env::set_var("PATH", prev),
                    None => std::env::remove_var("PATH"),
                }
            }
        }
    }

    let orig_path = std::env::var_os("PATH");
    let _restore = PathRestoreGuard(orig_path.clone());

    let tmp = TempDirGuard::new("lokiro-path-cache");
    let dir1 = tmp.path.join("bin1");
    let dir2 = tmp.path.join("bin2");
    std::fs::create_dir_all(&dir1).unwrap();
    std::fs::create_dir_all(&dir2).unwrap();

    let bin_stem = format!("lokiro_cache_probe_{}", uuid::Uuid::new_v4().simple());
    #[cfg(windows)]
    let bin_file_name = format!("{bin_stem}.exe");
    #[cfg(not(windows))]
    let bin_file_name = bin_stem.clone();

    let bin1 = dir1.join(&bin_file_name);
    let bin2 = dir2.join(&bin_file_name);
    std::fs::write(&bin1, b"stub1").unwrap();
    std::fs::write(&bin2, b"stub2").unwrap();

    let join_with_orig = |prefix: &std::path::Path| -> std::ffi::OsString {
        let mut paths = vec![prefix.to_path_buf()];
        if let Some(ref orig) = orig_path {
            paths.extend(std::env::split_paths(orig));
        }
        std::env::join_paths(paths).unwrap()
    };

    // 1. Prepend dir1 -> found at bin1, then delete bin1 while keeping PATH identical -> TTL cache hit!
    unsafe { std::env::set_var("PATH", join_with_orig(&dir1)); }
    assert_eq!(find_binary_in_path(&bin_stem), Some(bin1.clone()));
    std::fs::remove_file(&bin1).unwrap();
    assert_eq!(find_binary_in_path(&bin_stem), Some(bin1), "expected cached lookup within TTL when PATH is unchanged");

    // 2. Change PATH to prepend dir2 -> cache key changes immediately and resolves bin2!
    unsafe { std::env::set_var("PATH", join_with_orig(&dir2)); }
    assert_eq!(find_binary_in_path(&bin_stem), Some(bin2));

    // 3. Restore original PATH -> cache key changes and binary is no longer found.
    unsafe {
        match orig_path.as_ref() {
            Some(prev) => std::env::set_var("PATH", prev),
            None => std::env::remove_var("PATH"),
        }
    }
    assert_eq!(find_binary_in_path(&bin_stem), None);
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn windows_pathext_precedence_resolved_command_and_codex_v2_discovery_parsers() {
    use lokiro_runtime::find_binary_in_path;

    // 1. Windows PATHEXT precedence over extensionless POSIX shims & resolved .cmd execution
    #[cfg(windows)]
    {
        let _guard = ENV_PATH_TEST_LOCK.lock().unwrap();

        struct EnvRestoreGuard {
            path: Option<std::ffi::OsString>,
            pathext: Option<std::ffi::OsString>,
        }
        impl Drop for EnvRestoreGuard {
            fn drop(&mut self) {
                unsafe {
                    match self.path.as_ref() {
                        Some(v) => std::env::set_var("PATH", v),
                        None => std::env::remove_var("PATH"),
                    }
                    match self.pathext.as_ref() {
                        Some(v) => std::env::set_var("PATHEXT", v),
                        None => std::env::remove_var("PATHEXT"),
                    }
                }
            }
        }

        let orig_path = std::env::var_os("PATH");
        let orig_pathext = std::env::var_os("PATHEXT");
        let _restore = EnvRestoreGuard { path: orig_path.clone(), pathext: orig_pathext.clone() };

        let tmp = TempDirGuard::new("lokiro-win-pathext");
        let shim_dir = tmp.path.join("npm_bin");
        let shim_only_dir = tmp.path.join("posix_only");
        std::fs::create_dir_all(&shim_dir).unwrap();
        std::fs::create_dir_all(&shim_only_dir).unwrap();

        let stem = format!("lokiro_codex_shim_{}", Uuid::new_v4().simple());
        let posix_shim = shim_dir.join(&stem);
        let cmd_shim = shim_dir.join(format!("{stem}.cmd"));
        std::fs::write(&posix_shim, "#!/bin/sh\necho posix\n").unwrap();
        std::fs::write(&cmd_shim, "@echo off\r\necho codex-cli 0.167.0-test\r\n").unwrap();

        let mut paths = vec![shim_dir.clone()];
        if let Some(ref orig) = orig_path {
            paths.extend(std::env::split_paths(orig));
        }
        unsafe {
            std::env::set_var("PATH", std::env::join_paths(&paths).unwrap());
            std::env::set_var("PATHEXT", ".COM;.EXE;.BAT;.CMD");
        }

        // Must resolve `.cmd` ahead of extensionless POSIX shim in the same directory.
        assert_eq!(find_binary_in_path(&stem), Some(cmd_shim.clone()));
        assert_eq!(resolve_binary_path(&posix_shim.to_string_lossy()), cmd_shim);

        // Executable `.cmd` shim must run cleanly via `build_resolved_command`.
        let out = build_resolved_command(&stem)
            .arg("--version")
            .output()
            .await
            .expect("spawn resolved .cmd shim");
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "codex-cli 0.167.0-test");

        // When `.exe` is also present, PATHEXT order (.EXE before .CMD) chooses `.exe`,
        // and reversing PATHEXT (.CMD;.EXE) chooses `.cmd`.
        let exe_path = shim_dir.join(format!("{stem}.exe"));
        std::fs::write(&exe_path, b"fake-exe").unwrap();
        unsafe { std::env::set_var("PATHEXT", ".EXE;.CMD"); }
        assert_eq!(find_binary_in_path(&stem), Some(exe_path));
        unsafe { std::env::set_var("PATHEXT", ".CMD;.EXE"); }
        assert_eq!(find_binary_in_path(&stem), Some(cmd_shim.clone()));

        // Extensionless shim in an earlier PATH dir must not shadow `.cmd` in a later PATH dir.
        let stem2 = format!("lokiro_codex_split_{}", Uuid::new_v4().simple());
        std::fs::write(shim_only_dir.join(&stem2), "#!/bin/sh\n").unwrap();
        let cmd_in_second = shim_dir.join(format!("{stem2}.cmd"));
        std::fs::write(&cmd_in_second, "@echo off\r\necho ok\r\n").unwrap();
        let mut split_paths = vec![shim_only_dir.clone(), shim_dir.clone()];
        if let Some(ref orig) = orig_path {
            split_paths.extend(std::env::split_paths(orig));
        }
        unsafe {
            std::env::set_var("PATH", std::env::join_paths(&split_paths).unwrap());
            std::env::set_var("PATHEXT", ".COM;.EXE;.BAT;.CMD");
        }
        assert_eq!(find_binary_in_path(&stem2), Some(cmd_in_second));
    }

    // 2. Codex v2 `account/read` parsing (all account variants + strict redaction)
    let chatgpt_sub = parse_codex_account_response(&json!({
        "account": {
            "type": "chatgpt",
            "email": "secret-user@example.com",
            "planType": "team",
            "workspaceName": "Acme Engineering",
            "accessToken": "tok-should-never-be-kept"
        },
        "requiresOpenaiAuth": true,
        "workspaceRouting": { "chatgptAccountId": "acct-secret-id" }
    }));
    assert!(chatgpt_sub.authenticated);
    assert_eq!(chatgpt_sub.auth_type.as_deref(), Some("chatgpt"));
    assert_eq!(chatgpt_sub.plan_type.as_deref(), Some("team"));
    assert_eq!(chatgpt_sub.workspace_name.as_deref(), Some("Acme Engineering"));
    assert!(chatgpt_sub.requires_openai_auth);
    assert_eq!(chatgpt_sub.source, "app_server");
    let serialized = serde_json::to_string(&chatgpt_sub).unwrap();
    assert!(!serialized.contains("secret-user@example.com"), "email must never be retained: {serialized}");
    assert!(!serialized.contains("tok-should-never-be-kept"), "token must never be retained: {serialized}");
    assert!(!serialized.contains("acct-secret-id"), "account id must never be retained: {serialized}");
    assert!(chatgpt_sub.detail_summary().contains("ChatGPT Team — Acme Engineering"));

    let apikey_sub = parse_codex_account_response(&json!({ "account": { "type": "apiKey" }, "requiresOpenaiAuth": true }));
    assert!(apikey_sub.authenticated);
    assert_eq!(apikey_sub.auth_type.as_deref(), Some("apiKey"));
    assert!(apikey_sub.detail_summary().contains("API Key"));

    let bedrock_sub = parse_codex_account_response(&json!({ "account": { "type": "amazonBedrock", "usesCodexManagedCredentials": false }, "requiresOpenaiAuth": false }));
    assert!(bedrock_sub.authenticated);
    assert_eq!(bedrock_sub.auth_type.as_deref(), Some("amazonBedrock"));
    assert!(!bedrock_sub.requires_openai_auth);

    let gcp_sub = parse_codex_account_response(&json!({ "account": { "type": "gcp" }, "requiresOpenaiAuth": false }));
    assert!(gcp_sub.authenticated);
    assert_eq!(gcp_sub.auth_type.as_deref(), Some("gcp"));

    let logged_out = parse_codex_account_response(&json!({ "account": null, "requiresOpenaiAuth": true }));
    assert!(!logged_out.authenticated);
    assert!(logged_out.detail_summary().contains("Not signed in"));

    let login_cli_ok = parse_codex_login_status("Logged in using ChatGPT\n", true);
    assert!(login_cli_ok.authenticated);
    assert_eq!(login_cli_ok.auth_type.as_deref(), Some("chatgpt"));
    assert_eq!(login_cli_ok.source, "login_status");

    let login_cli_out = parse_codex_login_status("Not logged in\n", false);
    assert!(!login_cli_out.authenticated);

    // 3. Codex v2 `model/list` parsing
    let models = parse_codex_model_list_response(&json!({
        "data": [
            {
                "id": "gpt-6.3-astra",
                "model": "gpt-6.3-astra",
                "displayName": "GPT-6.3-Astra",
                "description": "Most capable coding model.",
                "isDefault": true,
                "hidden": false,
                "defaultReasoningEffort": "low",
                "supportedReasoningEfforts": [
                    { "reasoningEffort": "low", "description": "Fast" },
                    { "reasoningEffort": "medium", "description": "Balanced" },
                    { "reasoningEffort": "high", "description": "Deep" },
                    { "reasoningEffort": "xhigh", "description": "Extra deep" },
                    { "reasoningEffort": "ultra", "description": "Ultra" }
                ],
                "serviceTiers": [{ "id": "priority", "name": "Fast", "description": "2x speed" }],
                "upgrade": null
            },
            {
                "id": "gpt-5.6-legacy",
                "model": "gpt-5.6-legacy",
                "displayName": "GPT-5.6 Legacy",
                "description": "Older model.",
                "isDefault": false,
                "hidden": true,
                "defaultReasoningEffort": "medium",
                "supportedReasoningEfforts": [{ "reasoningEffort": "medium", "description": "Default" }],
                "serviceTiers": [],
                "upgrade": "gpt-6.3-astra"
            }
        ],
        "nextCursor": null
    }));
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].id, "gpt-6.3-astra");
    assert!(models[0].is_default);
    assert!(!models[0].hidden);
    assert_eq!(models[0].parsed_default_effort(), Some(ReasoningEffort::Low));
    assert_eq!(
        models[0].parsed_supported_efforts(),
        vec![ReasoningEffort::Low, ReasoningEffort::Medium, ReasoningEffort::High, ReasoningEffort::XHigh, ReasoningEffort::Max]
    );
    assert_eq!(models[0].service_tiers.len(), 1);
    assert_eq!(models[0].service_tiers[0].id, "priority");
    assert!(models[1].hidden);
    assert_eq!(models[1].upgrade.as_deref(), Some("gpt-6.3-astra"));
}

#[tokio::test]
async fn codex_exec_stdin_delivery_and_app_server_v2_end_to_end_via_mock_shim() {
    use lokiro_runtime::{find_binary_in_path, probe_codex_discovery_with_bin};

    let Some(node_bin) = find_binary_in_path("node") else {
        return;
    };
    let tmp = TempDirGuard::new("lokiro-codex-e2e-shim");
    let script_path = tmp.path.join("fake_codex.js");
    std::fs::write(
        &script_path,
        r#"
const fs = require('fs');
const readline = require('readline');
const args = process.argv.slice(2);
if (args[0] === 'exec') {
  let stdinData = '';
  process.stdin.setEncoding('utf8');
  process.stdin.on('data', chunk => { stdinData += chunk; });
  process.stdin.on('end', () => {
    const lastArg = args[args.length - 1];
    console.log(JSON.stringify({ type: 'thread.started', thread_id: 'th-exec-stdin-1' }));
    console.log(JSON.stringify({
      type: 'item.completed',
      item: { type: 'agent_message', text: `last=${lastArg};lines=${stdinData.split('\n').length};body=${stdinData.trim()}` }
    }));
    console.log(JSON.stringify({ type: 'turn.completed', usage: { input_tokens: 12, output_tokens: 8 } }));
  });
} else if (args[0] === 'app-server') {
  const mode = process.env.FAKE_CODEX_APP_SERVER_MODE || 'ok';
  const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
  let mcpFlag = '';
  for (let i = 0; i < args.length - 1; i++) {
    if (args[i] === '-c' && args[i + 1].includes('mcp_servers.lokiro.url')) {
      mcpFlag = args[i + 1];
    }
  }
  let sawPermResp = null;
  rl.on('line', (line) => {
    if (!line.trim()) return;
    const msg = JSON.parse(line);
    if (msg.method === 'initialize') {
      console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { userAgent: 'fake-codex/0.167.0' } }));
    } else if (msg.method === 'account/read') {
      console.log(JSON.stringify({
        jsonrpc: '2.0', id: msg.id,
        result: {
          account: { type: 'chatgpt', email: 'hidden@example.com', planType: 'pro', workspaceName: 'Test WS' },
          requiresOpenaiAuth: true
        }
      }));
    } else if (msg.method === 'model/list') {
      console.log(JSON.stringify({
        jsonrpc: '2.0', id: msg.id,
        result: {
          data: [{
            id: 'gpt-6.3-astra', model: 'gpt-6.3-astra', displayName: 'GPT-6.3-Astra',
            description: 'Flagship model', isDefault: true, hidden: false,
            defaultReasoningEffort: 'high',
            supportedReasoningEfforts: [{ reasoningEffort: 'high', description: 'Deep' }],
            serviceTiers: [{ id: 'priority', name: 'Fast', description: '2x' }],
            upgrade: null
          }],
          nextCursor: null
        }
      }));
    } else if (msg.method === 'thread/start') {
      console.log(JSON.stringify({
        jsonrpc: '2.0', id: msg.id,
        result: { thread: { id: 'th-v2-e2e-1' }, model: msg.params?.model || 'gpt-6.3-astra' }
      }));
    } else if (msg.method === 'turn/start') {
      console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { turn: { id: 'turn-1', status: 'inProgress', items: [] } } }));
      if (mode === 'fail_turn') {
        console.log(JSON.stringify({
          jsonrpc: '2.0', method: 'turn/completed',
          params: { threadId: 'th-v2-e2e-1', turn: { id: 'turn-1', status: 'failed', items: [], error: { message: 'quota exhausted' } } }
        }));
      } else {
        console.log(JSON.stringify({
          jsonrpc: '2.0', id: 'perm-1', method: 'item/permissions/requestApproval',
          params: { cwd: process.cwd(), itemId: 'it-1', threadId: 'th-v2-e2e-1', turnId: 'turn-1', reason: 'Need network', permissions: { network: { enabled: true } } }
        }));
      }
    } else if (msg.id === 'perm-1' && msg.result) {
      sawPermResp = msg.result;
      console.log(JSON.stringify({
        jsonrpc: '2.0', method: 'model/rerouted',
        params: { threadId: 'th-v2-e2e-1', turnId: 'turn-1', fromModel: 'gpt-6.3-astra', toModel: 'gpt-6.2-sol', reason: 'highRiskCyberActivity' }
      }));
      console.log(JSON.stringify({
        jsonrpc: '2.0', method: 'item/agentMessage/delta',
        params: { delta: `mcp=${mcpFlag};permScope=${sawPermResp.scope};net=${sawPermResp.permissions?.network?.enabled}` }
      }));
      console.log(JSON.stringify({
        jsonrpc: '2.0', method: 'turn/completed',
        params: { threadId: 'th-v2-e2e-1', turn: { id: 'turn-1', status: 'completed', items: [], error: null } }
      }));
    }
  });
}
"#,
    )
    .unwrap();

    #[cfg(windows)]
    let shim_path = {
        let cmd_path = tmp.path.join("fake_codex.cmd");
        std::fs::write(
            &cmd_path,
            format!("@echo off\r\n\"{}\" \"{}\" %*\r\n", node_bin.display(), script_path.display()),
        )
        .unwrap();
        cmd_path
    };
    #[cfg(not(windows))]
    let shim_path = {
        use std::os::unix::fs::PermissionsExt;
        let sh_path = tmp.path.join("fake_codex.sh");
        std::fs::write(
            &sh_path,
            format!("#!/bin/sh\nexec \"{}\" \"{}\" \"$@\"\n", node_bin.display(), script_path.display()),
        )
        .unwrap();
        let mut perms = std::fs::metadata(&sh_path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&sh_path, perms).unwrap();
        sh_path
    };

    let shim_str = shim_path.to_string_lossy().into_owned();

    // 1. CodexExecAdapter delivers multi-line prompt via stdin (`-`) cleanly even over Windows `.cmd` shim.
    let exec_adapter = CodexExecAdapter::new(&shim_str);
    let task = sample_task("t-stdin", vec!["src/**"], IsolationMode::SharedLock);
    let mut exec_ctx = sample_ctx(tmp.path.clone(), task.clone());
    exec_ctx.prompt = "Line 1 with & | < > \"quotes\"\nLine 2 Master Context".to_string();
    let (tx_exec, _rx_exec) = mpsc::channel(32);
    let exec_out = exec_adapter.execute(exec_ctx, tx_exec).await.expect("codex exec stdin e2e");
    assert!(exec_out.summary.contains("last=-"), "expected stdin `-` marker: {}", exec_out.summary);
    assert!(exec_out.summary.contains("lines=2"), "expected multiline stdin delivery: {}", exec_out.summary);
    assert!(exec_out.summary.contains("Line 2 Master Context"), "expected full prompt body: {}", exec_out.summary);

    // 2. Live discovery probe (`account/read` + `model/list`) over the shim + caching.
    let snap = probe_codex_discovery_with_bin(&shim_str, true).await;
    assert!(snap.subscription.authenticated);
    assert_eq!(snap.subscription.auth_type.as_deref(), Some("chatgpt"));
    assert_eq!(snap.subscription.plan_type.as_deref(), Some("pro"));
    assert_eq!(snap.subscription.workspace_name.as_deref(), Some("Test WS"));
    assert_eq!(snap.models.len(), 1);
    assert_eq!(snap.models[0].id, "gpt-6.3-astra");

    // 3. CodexAppServerAdapter v2 e2e: MCP `-c` propagation, permissions approval response, model/rerouted.
    let app_adapter = CodexAppServerAdapter::new(&shim_str);
    let mut app_ctx = sample_ctx(tmp.path.clone(), task);
    app_ctx.task.approval_policy = ApprovalPolicy::BeforeExecute;
    app_ctx.model = Some("gpt-6.3-astra".to_string());
    let (bridge, mut appr_rx) = ApprovalBridge::channel(4);
    app_ctx.approval_handler = Some(bridge.into_callback());
    let approver = tokio::spawn(async move {
        let prompt = appr_rx.recv().await.expect("receive permissions approval");
        assert_eq!(prompt.request.kind, ApprovalKind::Custom);
        prompt.responder.send(ApprovalDecision::Accept).unwrap();
    });
    let (tx_app, mut rx_app) = mpsc::channel(32);
    let app_out = app_adapter.execute(app_ctx, tx_app).await.expect("codex app-server v2 e2e");
    approver.await.unwrap();
    assert!(
        app_out.summary.contains("http://127.0.0.1:8787/mcp"),
        "expected -c mcp_servers.lokiro.url to reach app-server through shim: {}",
        app_out.summary
    );
    assert!(app_out.summary.contains("permScope=turn"), "expected v2 permissions scope: {}", app_out.summary);
    assert!(app_out.summary.contains("net=true"), "expected v2 permissions payload: {}", app_out.summary);
    assert_eq!(app_out.raw_output.as_ref().and_then(|v| v["effective_model"].as_str()), Some("gpt-6.2-sol"));

    let mut saw_reroute_event = false;
    while let Ok(ev) = rx_app.try_recv() {
        if let AdapterEvent::ConversationState { model: Some(m), .. } = ev
            && m == "gpt-6.2-sol"
        {
            saw_reroute_event = true;
        }
    }
    assert!(saw_reroute_event, "expected model/rerouted ConversationState event");
}

#[tokio::test]
async fn antigravity_resolved_model_skips_full_transcript_scan_adaptive_poll_and_list_projects_cache() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Part 1: Once resolved_model is known, appending non-model data to a large transcript (>64 KiB)
    // must NOT trigger a full-file scan back to byte 0, while still detecting transcript activity.
    {
        let tmp_brain = TempDirGuard::new("lokiro-agy-no-full-rescan");
        let conv_id = "conv-no-full-rescan";
        let logs_dir = tmp_brain.path.join(conv_id).join(".system_generated").join("logs");
        std::fs::create_dir_all(&logs_dir).unwrap();
        let transcript_path = logs_dir.join("transcript.jsonl");

        // Place a different model ONLY at byte 0 followed by >80 KiB of padding with no "model" field.
        let mut content = String::from("{\"step_index\":0,\"type\":\"PLANNER_RESPONSE\",\"model\":\"early-byte0-model\"}\n");
        let pad_line = format!("{{\"step_index\":1,\"type\":\"TOOL_OUTPUT\",\"content\":\"{}\"}}\n", "z".repeat(2048));
        for _ in 0..45 { content.push_str(&pad_line); }
        std::fs::write(&transcript_path, &content).unwrap();

        let (listener, addr) = bind_mock().await;
        let transcript_for_srv = transcript_path.clone();
        let srv = tokio::spawn(async move {
            for req_idx in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let _ = read_http_request(&mut sock).await;
                let resp_body = match req_idx {
                    0 => json!({ "conversation": { "id": conv_id, "model": "resolved-from-create", "state": { "runState": "RUN_STATE_RUNNING", "updateTime": "2026-12-01T10:00:00Z", "summary": "" } } }),
                    1 => {
                        // Append a non-model entry so transcript fingerprint changes while GetConversation omits model.
                        let mut f = std::fs::OpenOptions::new().append(true).open(&transcript_for_srv).unwrap();
                        use std::io::Write;
                        writeln!(f, "{{\"step_index\":2,\"type\":\"TOOL_OUTPUT\",\"content\":\"more progress\"}}").unwrap();
                        json!({ "conversation": { "id": conv_id, "state": { "runState": "RUN_STATE_RUNNING", "updateTime": "2026-12-01T10:00:00Z", "summary": "" } } })
                    }
                    _ => json!({ "conversation": { "id": conv_id, "state": { "runState": "RUN_STATE_IDLE", "updateTime": "2026-12-01T10:00:05Z", "summary": "Done" } } }),
                };
                write_http_json(&mut sock, "200 OK", &resp_body).await;
            }
        });

        let adapter = AntigravityConversationAdapter::with_endpoint(format!("http://{addr}"), "csrf-nfr", None)
            .with_poll_interval(Duration::from_millis(20))
            .with_brain_dir(&tmp_brain.path);
        let task = sample_task("t-nfr", vec!["src/**"], IsolationMode::SharedLock);
        let ctx = sample_ctx(PathBuf::from("."), task);
        let (tx, mut rx) = mpsc::channel(32);
        let outcome = adapter.execute(ctx, tx).await.unwrap();
        let raw = outcome.raw_output.unwrap();

        assert_eq!(
            raw["resolved_model"], "resolved-from-create",
            "full-file fallback must not overwrite an already-resolved model from byte 0"
        );
        let mut saw_activity_progress = false;
        while let Ok(ev) = rx.try_recv() {
            if let AdapterEvent::Progress { message, .. } = ev
                && message.contains("active progress detected")
            {
                saw_activity_progress = true;
            }
        }
        assert!(saw_activity_progress, "expected lightweight metadata fingerprint to still report transcript activity");
        srv.await.unwrap();
    }

    // Part 2: Default poll configuration (without with_poll_interval) uses adaptive 500ms early polling
    // and converges well below the legacy 2000ms fixed interval.
    {
        let (listener, addr) = bind_mock().await;
        let srv = tokio::spawn(async move {
            for req_idx in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let _ = read_http_request(&mut sock).await;
                let resp = if req_idx == 0 {
                    json!({ "conversation": { "id": "conv-adaptive-fast", "state": { "runState": "RUN_STATE_RUNNING", "summary": "" } } })
                } else {
                    json!({ "conversation": { "id": "conv-adaptive-fast", "state": { "runState": "RUN_STATE_IDLE", "summary": "Fast done" } } })
                };
                write_http_json(&mut sock, "200 OK", &resp).await;
            }
        });

        let adapter = AntigravityConversationAdapter::with_endpoint(format!("http://{addr}"), "csrf-adapt", None);
        let task = sample_task("t-adapt", vec!["src/**"], IsolationMode::SharedLock);
        let ctx = sample_ctx(PathBuf::from("."), task);
        let (tx, _rx) = mpsc::channel(16);
        let started = std::time::Instant::now();
        let outcome = adapter.execute(ctx, tx).await.unwrap();
        let elapsed = started.elapsed();
        assert_eq!(outcome.summary, "Fast done");
        assert!(
            elapsed < Duration::from_millis(1600),
            "expected adaptive early polling (~500ms) to finish well under 2000ms, took {elapsed:?}"
        );
        srv.await.unwrap();
    }

    // Part 3: list_projects() caches per endpoint (30s TTL) across adapter instances and invalidates on create_project().
    {
        let (listener, addr) = bind_mock().await;
        let list_hits = Arc::new(AtomicUsize::new(0));
        let list_hits_srv = Arc::clone(&list_hits);
        let srv = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (path, _) = read_http_request(&mut sock).await;
                if path.ends_with("/product.v1.ProjectService/ListProjects") {
                    let count = list_hits_srv.fetch_add(1, Ordering::SeqCst) + 1;
                    let projects = if count == 1 {
                        json!([{ "id": "proj-1", "name": "one", "workspacePaths": ["/tmp/one"] }])
                    } else {
                        json!([
                            { "id": "proj-1", "name": "one", "workspacePaths": ["/tmp/one"] },
                            { "id": "proj-2", "name": "two", "workspacePaths": ["/tmp/two"] }
                        ])
                    };
                    write_http_json(&mut sock, "200 OK", &json!({ "projects": projects })).await;
                } else if path.ends_with("/product.v1.ProjectService/CreateProject") {
                    write_http_json(
                        &mut sock,
                        "200 OK",
                        &json!({ "project": { "id": "proj-2", "name": "two", "workspacePaths": ["/tmp/two"] } }),
                    ).await;
                } else {
                    panic!("unexpected RPC path: {path}");
                }
            }
        });

        let endpoint = format!("http://{addr}");
        let adapter1 = AntigravityConversationAdapter::with_endpoint(endpoint.clone(), "csrf-cache", None);
        let adapter2 = AntigravityConversationAdapter::with_endpoint(endpoint, "csrf-cache", None);

        let first = adapter1.list_projects().await.unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(list_hits.load(Ordering::SeqCst), 1);

        // Second call (even on a separate instance targeting the same endpoint) hits the 30s cache.
        let second = adapter2.list_projects().await.unwrap();
        assert_eq!(second.len(), 1);
        assert_eq!(list_hits.load(Ordering::SeqCst), 1);

        // create_project invalidates the endpoint cache so the next list_projects refreshes.
        let created = adapter1.create_project("two", std::path::Path::new("/tmp/two")).await.unwrap();
        assert_eq!(created.as_ref().map(|p| p.id.as_str()), Some("proj-2"));

        let third = adapter2.list_projects().await.unwrap();
        assert_eq!(third.len(), 2);
        assert_eq!(list_hits.load(Ordering::SeqCst), 2);
        srv.await.unwrap();
    }
}

#[tokio::test]
async fn cleanup_worktree_removes_empty_parent_run_dir_without_affecting_sibling() {
    let temp = TempDirGuard::new("lokiro-wt-parent-cleanup");
    let repo = &temp.path;

    run_git_cmd(repo, &["init", "-b", "main"]).await;
    run_git_cmd(repo, &["config", "user.name", "Lokiro Test"]).await;
    run_git_cmd(repo, &["config", "user.email", "lokiro-test@example.com"]).await;
    std::fs::write(repo.join("README.md"), "# Base\n").unwrap();
    run_git_cmd(repo, &["add", "README.md"]).await;
    run_git_cmd(repo, &["commit", "-m", "initial"]).await;

    let mgr = WorktreeManager::new();
    let wt_a = mgr.create_worktree(repo, "run-parent1111", "task-aaaa1111", Some("main")).await.expect("create wt_a");
    let wt_b = mgr.create_worktree(repo, "run-parent1111", "task-bbbb2222", Some("main")).await.expect("create wt_b");
    let run_dir = wt_a.worktree_path.parent().unwrap().to_path_buf();
    assert_eq!(Some(run_dir.as_path()), wt_b.worktree_path.parent());
    assert!(run_dir.is_dir());

    std::fs::write(wt_b.worktree_path.join("sibling.txt"), "keep me\n").unwrap();

    // Cleaning up only task A must keep `<run_short>` and active sibling task B intact.
    mgr.cleanup_worktree(repo, &wt_a.worktree_path, Some(&wt_a.branch)).await.expect("cleanup wt_a");
    assert!(!wt_a.worktree_path.exists());
    assert!(run_dir.is_dir(), "parent run dir must remain while sibling worktree exists");
    assert!(wt_b.worktree_path.is_dir());
    assert_eq!(std::fs::read_to_string(wt_b.worktree_path.join("sibling.txt")).unwrap(), "keep me\n");

    // Cleaning up the final task B must automatically remove the now-empty `<run_short>` dir.
    mgr.cleanup_worktree(repo, &wt_b.worktree_path, Some(&wt_b.branch)).await.expect("cleanup wt_b");
    assert!(!wt_b.worktree_path.exists());
    assert!(!run_dir.exists(), "empty parent <run_short> directory should be automatically removed");
}

#[tokio::test]
async fn list_and_prune_stale_worktrees_respects_protection_and_dry_run() {
    use std::collections::HashSet;

    let temp = TempDirGuard::new("lokiro-wt-prune");
    let repo = temp.path.join("repo");
    std::fs::create_dir_all(&repo).unwrap();

    run_git_cmd(&repo, &["init", "-b", "main"]).await;
    run_git_cmd(&repo, &["config", "user.name", "Lokiro Test"]).await;
    run_git_cmd(&repo, &["config", "user.email", "lokiro-test@example.com"]).await;
    std::fs::write(repo.join("README.md"), "# Base\n").unwrap();
    run_git_cmd(&repo, &["add", "README.md"]).await;
    run_git_cmd(&repo, &["commit", "-m", "initial"]).await;

    let mgr = WorktreeManager::new();

    // 1. Protected by path
    let wt_prot_path = mgr.create_worktree(&repo, "run-prot1111", "task-path1111", Some("main")).await.unwrap();
    // 2. Protected by branch
    let wt_prot_branch = mgr.create_worktree(&repo, "run-prot2222", "task-brnc2222", Some("main")).await.unwrap();
    // 3. Stale registered worktree
    let wt_stale = mgr.create_worktree(&repo, "run-stal3333", "task-reg03333", Some("main")).await.unwrap();
    // 4. Unregistered orphan directory under `.lokiro/worktrees/`
    let orphan_dir = repo.join(".lokiro").join("worktrees").join("run-orph").join("task-dir0");
    std::fs::create_dir_all(&orphan_dir).unwrap();
    std::fs::write(orphan_dir.join("stray.txt"), "orphan\n").unwrap();
    // 5. Pre-existing empty run directory
    let empty_run_dir = repo.join(".lokiro").join("worktrees").join("run-empt");
    std::fs::create_dir_all(&empty_run_dir).unwrap();
    // 6. Orphan branch-only `lokiro/*` ref
    run_git_cmd(&repo, &["branch", "lokiro/run-brnc/task-only", "HEAD"]).await;
    // 7. External non-Lokiro worktree that must never be listed or touched
    let external_wt = temp.path.join("external-wt");
    let ext_str = external_wt.to_string_lossy().replace('\\', "/");
    run_git_cmd(&repo, &["worktree", "add", "-b", "feature/external-work", &ext_str, "HEAD"]).await;

    let listed = mgr.list_lokiro_worktrees(&repo).await.expect("list lokiro worktrees");
    assert_eq!(listed.len(), 5, "expected 3 registered + 1 orphan dir + 1 orphan branch: {listed:?}");
    assert!(!listed.iter().any(|e| e.branch.as_deref() == Some("feature/external-work")));

    let orphan_branch_entry = listed.iter().find(|e| e.branch.as_deref() == Some("lokiro/run-brnc/task-only")).unwrap();
    assert!(!orphan_branch_entry.registered);
    assert!(!orphan_branch_entry.path_exists);
    assert!(orphan_branch_entry.branch_exists);

    let orphan_dir_entry = listed.iter().find(|e| e.run_short.as_deref() == Some("run-orph")).unwrap();
    assert!(!orphan_dir_entry.registered);
    assert!(orphan_dir_entry.path_exists);
    assert!(!orphan_dir_entry.branch_exists);

    let mut protected_paths = HashSet::new();
    protected_paths.insert(wt_prot_path.worktree_path.clone());
    let mut protected_branches = HashSet::new();
    protected_branches.insert(wt_prot_branch.branch.clone());

    // Dry-run must accurately preview removals without modifying disk or Git refs.
    let dry_report = mgr
        .prune_stale_worktrees(&repo, &protected_branches, &protected_paths, true)
        .await
        .expect("dry run prune");
    assert!(dry_report.dry_run);
    assert!(!dry_report.git_pruned);
    assert!(dry_report.errors.is_empty(), "errors={:?}", dry_report.errors);
    assert_eq!(dry_report.skipped_protected.len(), 2, "skipped={:?}", dry_report.skipped_protected);
    assert_eq!(dry_report.removed_worktrees.len(), 2, "removed_worktrees={:?}", dry_report.removed_worktrees);
    assert!(dry_report.removed_branches.contains(&wt_stale.branch));
    assert!(dry_report.removed_branches.contains(&"lokiro/run-brnc/task-only".to_string()));
    assert_eq!(dry_report.removed_empty_run_dirs.len(), 3, "empty_run_dirs={:?}", dry_report.removed_empty_run_dirs);

    // Everything must still exist after dry_run = true.
    assert!(wt_stale.worktree_path.exists());
    assert!(orphan_dir.exists());
    assert!(empty_run_dir.exists());

    // Actual prune (`dry_run = false`) removes stale worktrees, orphan branches, and empty run dirs while preserving protected & external items.
    let report = mgr
        .prune_stale_worktrees(&repo, &protected_branches, &protected_paths, false)
        .await
        .expect("actual prune");
    assert!(!report.dry_run);
    assert!(report.git_pruned);
    assert!(report.errors.is_empty(), "errors={:?}", report.errors);
    assert_eq!(report.skipped_protected.len(), 2);
    assert_eq!(report.removed_worktrees.len(), 2);
    assert!(report.removed_branches.contains(&wt_stale.branch));
    assert!(report.removed_branches.contains(&"lokiro/run-brnc/task-only".to_string()));
    assert_eq!(report.removed_empty_run_dirs.len(), 3, "empty_run_dirs={:?}", report.removed_empty_run_dirs);

    // Stale items are gone.
    assert!(!wt_stale.worktree_path.exists());
    assert!(!wt_stale.worktree_path.parent().unwrap().exists());
    assert!(!orphan_dir.exists());
    assert!(!orphan_dir.parent().unwrap().exists());
    assert!(!empty_run_dir.exists());

    // Protected and external items remain completely untouched.
    assert!(wt_prot_path.worktree_path.exists());
    assert!(wt_prot_branch.worktree_path.exists());
    assert!(external_wt.exists());
    let remaining_branches = run_git_cmd(&repo, &["branch", "--list"]).await;
    assert!(remaining_branches.contains(&wt_prot_path.branch));
    assert!(remaining_branches.contains(&wt_prot_branch.branch));
    assert!(remaining_branches.contains("feature/external-work"));
    assert!(!remaining_branches.contains(&wt_stale.branch));
    assert!(!remaining_branches.contains("lokiro/run-brnc/task-only"));

    let after = mgr.list_lokiro_worktrees(&repo).await.unwrap();
    assert_eq!(after.len(), 2, "only protected entries should remain: {after:?}");
}

#[tokio::test]
async fn subagent_assist_policy_flows_through_antigravity_and_codex_adapters_with_fallback() {
    use lokiro_core::SubagentAssistPolicy;
    use tokio::sync::Mutex;

    // 1. ExecutionContext::subagent_policy default + ctx.metadata precedence
    let mut task = sample_task("t-sub-rt", vec!["crates/lokiro-runtime/**"], IsolationMode::GitWorktree);
    let mut ctx = sample_ctx(PathBuf::from("/tmp/repo"), task.clone());
    assert_eq!(ctx.subagent_policy(), SubagentAssistPolicy::default());

    task.metadata = json!({ "subagent_assist": true, "subagent_max_parallel": 6 });
    ctx.task = task.clone();
    assert!(ctx.subagent_policy().enabled);
    assert_eq!(ctx.subagent_policy().max_parallel_subagents, 6);

    ctx.metadata = json!({ "subagent_assist": false });
    assert!(!ctx.subagent_policy().enabled);

    // 2. Antigravity bootstrap & worker instructions include default subagent guidance and honor disable
    let bootstrap = AntigravityConnector::render_agent_bootstrap_prompt(
        "ws-1", "worker", AgentProvider::Antigravity, AgentTransport::McpStreamableHttp, None, None, &[], "http://127.0.0.1:7420/mcp",
    );
    assert!(bootstrap.contains("Subagent Parallel Assistance"));
    let instr_enabled = AntigravityConnector::render_worker_instructions("ws-1", &task, 7420);
    assert!(instr_enabled.contains("Subagent Parallel Assist: enabled (max 6 parallel subagents"));
    let mut disabled_task = task.clone();
    disabled_task.metadata = json!({ "subagent_assist": false });
    let instr_disabled = AntigravityConnector::render_worker_instructions("ws-1", &disabled_task, 7420);
    assert!(instr_disabled.contains("Subagent Parallel Assist: disabled"));

    // 3. Codex CLI args, App-Server handshake config, and compatibility fallback builder
    let enabled_ctx = sample_ctx(PathBuf::from("/tmp/repo"), task.clone());
    let exec_args = CodexExecAdapter::build_args(&enabled_ctx);
    assert!(exec_args.contains(&"features.multi_agent=true".to_string()));
    assert!(exec_args.contains(&"agents.max_threads=6".to_string()));

    let compat_args = CodexExecAdapter::build_args_with_subagent_config(&enabled_ctx, false);
    assert!(!compat_args.iter().any(|a| a.contains("multi_agent") || a.contains("max_threads")));

    let disabled_ctx = sample_ctx(PathBuf::from("/tmp/repo"), disabled_task.clone());
    let disabled_args = CodexExecAdapter::build_args(&disabled_ctx);
    assert!(disabled_args.contains(&"features.multi_agent=false".to_string()));
    assert!(!disabled_args.iter().any(|a| a.contains("max_threads")));

    let (_, _, start_req) = CodexAppServerAdapter::build_handshake_requests(&enabled_ctx);
    assert_eq!(start_req["params"]["config"]["features"]["multi_agent"], true);
    assert_eq!(start_req["params"]["config"]["agents"]["max_threads"], 6);
    assert_eq!(start_req["params"]["config"]["mcp_servers"]["lokiro"]["url"], "http://127.0.0.1:8787/mcp");
    let (_, _, compat_req) = CodexAppServerAdapter::build_handshake_requests_with_subagent_config(&enabled_ctx, false);
    assert!(compat_req["params"]["config"].get("features").is_none());
    assert!(compat_req["params"]["config"].get("agents").is_none());
    assert_eq!(compat_req["params"]["config"]["mcp_servers"]["lokiro"]["url"], "http://127.0.0.1:8787/mcp");
    let mut no_mcp_ctx = enabled_ctx.clone();
    no_mcp_ctx.mcp_server_url = None;
    let (_, _, compat_no_mcp) = CodexAppServerAdapter::build_handshake_requests_with_subagent_config(&no_mcp_ctx, false);
    assert!(compat_no_mcp["params"].get("config").is_none());

    // 4. Codex JSONL & App-Server subagent/collab event parsing
    let collab_evt = CodexExecAdapter::parse_jsonl_line(
        "step-sub",
        r#"{"type":"item.started","item":{"type":"collab_tool_call","tool":"spawn_agent","receiver_thread_ids":["th-sub-1"]}}"#,
    )
    .expect("collab item event");
    assert!(matches!(collab_evt, AdapterEvent::ToolCall { ref tool_name, .. } if tool_name == "subagent:spawn_agent"));

    let subagent_prog = CodexExecAdapter::parse_jsonl_line(
        "step-sub",
        r#"{"type":"subagent.completed","summary":"worker finished unit tests"}"#,
    )
    .expect("subagent progress event");
    assert!(matches!(subagent_prog, AdapterEvent::Progress { ref message, .. } if message.contains("worker finished unit tests")));

    let notif_tool = parse_codex_notification(
        "step-sub",
        "item/collabToolCall/started",
        &json!({ "tool": "wait_agent", "receiver_thread_ids": ["th-sub-1"] }),
    )
    .expect("collab notification");
    assert!(matches!(notif_tool, AdapterEvent::ToolCall { ref tool_name, .. } if tool_name == "subagent:wait_agent"));

    let notif_prog = parse_codex_notification(
        "step-sub",
        "subagent/status",
        &json!({ "message": "subagent running checks" }),
    )
    .expect("subagent status notification");
    assert!(matches!(notif_prog, AdapterEvent::Progress { ref message, .. } if message.contains("subagent running checks")));

    // 5. AntigravityConversationAdapter tags + telemetry_output reflect subagent policy
    let recorded_tags: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded_tags_srv = recorded_tags.clone();
    let seq = Arc::new(AtomicUsize::new(0));
    let seq_srv = seq.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { break; };
            let tags_ref = recorded_tags_srv.clone();
            let seq_ref = seq_srv.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 32768];
                let Ok(n) = sock.read(&mut buf).await else { return; };
                if n == 0 { return; }
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let body_str = req.split("\r\n\r\n").nth(1).unwrap_or("{}");
                let body: serde_json::Value = serde_json::from_str(body_str).unwrap_or_else(|_| json!({}));
                let resp = if req.contains("CreateConversation") {
                    let tags: Vec<String> = body["tags"]
                        .as_array()
                        .map(|arr| arr.iter().filter_map(|v| v.as_str().map(ToString::to_string)).collect())
                        .unwrap_or_default();
                    tags_ref.lock().await.push(tags);
                    let id = format!("conv-sub-{}", seq_ref.fetch_add(1, Ordering::SeqCst));
                    json!({
                        "conversation": { "id": id, "state": { "runState": "RUN_STATE_RUNNING", "summary": "running" } }
                    })
                } else {
                    let cid = body["conversationId"].as_str().unwrap_or("conv-sub");
                    json!({
                        "conversation": { "id": cid, "state": { "runState": "RUN_STATE_IDLE", "summary": "done" } }
                    })
                };
                let resp_text = resp.to_string();
                let http = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_text.len(),
                    resp_text
                );
                let _ = sock.write_all(http.as_bytes()).await;
            });
        }
    });

    let adapter = AntigravityConversationAdapter::with_endpoint(format!("http://{addr}"), "csrf-sub", None)
        .with_poll_interval(Duration::from_millis(5));
    let (tx1, _rx1) = mpsc::channel(32);
    let out_enabled = adapter.execute(enabled_ctx, tx1).await.unwrap();
    let raw_enabled = out_enabled.raw_output.unwrap();
    assert_eq!(raw_enabled["subagent_assist"], true);
    assert_eq!(raw_enabled["subagent_max_parallel"], 6);

    let (tx2, _rx2) = mpsc::channel(32);
    let out_disabled = adapter.execute(disabled_ctx, tx2).await.unwrap();
    let raw_disabled = out_disabled.raw_output.unwrap();
    assert_eq!(raw_disabled["subagent_assist"], false);

    let seen_tags = recorded_tags.lock().await;
    assert_eq!(seen_tags.len(), 2);
    assert!(seen_tags[0].iter().any(|t| t == "subagents-enabled"));
    assert!(seen_tags[1].iter().any(|t| t == "subagents-disabled"));

    srv.abort();
}

#[tokio::test]
async fn dirty_repo_non_overlapping_hunks_auto_merge_via_three_way() {
    let temp = TempDirGuard::new("wt-dirty-auto-merge");
    let repo_root = temp.path.join("repo");
    std::fs::create_dir_all(&repo_root).unwrap();

    run_git_cmd(&repo_root, &["init", "-b", "main"]).await;
    run_git_cmd(&repo_root, &["config", "user.email", "test@lokiro.local"]).await;
    run_git_cmd(&repo_root, &["config", "user.name", "Lokiro Tester"]).await;

    let base_text = (1..=20).map(|i| format!("line-{i:02}\n")).collect::<String>();
    std::fs::write(repo_root.join("shared.txt"), &base_text).unwrap();
    std::fs::write(repo_root.join("unrelated.txt"), "unrelated base\n").unwrap();
    run_git_cmd(&repo_root, &["add", "-A"]).await;
    run_git_cmd(&repo_root, &["commit", "-m", "init"]).await;

    let mgr = WorktreeManager::new();
    let wt = mgr.create_worktree(&repo_root, "run-dirty-auto", "task-1", Some("main")).await.unwrap();

    // Branch edits line 2.
    let branch_text = base_text.replace("line-02\n", "line-02-from-branch\n");
    std::fs::write(wt.worktree_path.join("shared.txt"), &branch_text).unwrap();
    mgr.commit_worktree_changes(&wt.worktree_path, "feat: edit line 2").await.unwrap();

    // Ensure a pre-existing user stash is never dropped (create BEFORE leaving dirty local edits).
    std::fs::write(repo_root.join("stash_marker.txt"), "user stash\n").unwrap();
    run_git_cmd(&repo_root, &["stash", "push", "-u", "-m", "user-keep"]).await;
    let stash_before = std::process::Command::new(resolve_git_binary()).args(["rev-parse", "--verify", "refs/stash"]).current_dir(&repo_root).output().unwrap();
    assert!(stash_before.status.success());

    // Local working tree edits line 19 and unrelated.txt (uncommitted).
    let local_text = base_text.replace("line-19\n", "line-19-from-local\n");
    std::fs::write(repo_root.join("shared.txt"), &local_text).unwrap();
    std::fs::write(repo_root.join("unrelated.txt"), "unrelated dirty local\n").unwrap();

    let outcome = mgr.merge_worktree_to_base_detailed(&repo_root, &wt.branch, "main").await.expect("auto merge should succeed");
    assert!(matches!(outcome, lokiro_runtime::MergeWorktreeOutcome::Merged { .. }), "expected clean 3-way auto-merge, got {outcome:?}");

    let final_shared = std::fs::read_to_string(repo_root.join("shared.txt")).unwrap();
    assert!(final_shared.contains("line-02-from-branch"), "missing branch edit: {final_shared}");
    assert!(final_shared.contains("line-19-from-local"), "missing local edit: {final_shared}");
    assert!(!final_shared.contains("<<<<<<<"), "unexpected conflict markers: {final_shared}");
    assert_eq!(std::fs::read_to_string(repo_root.join("unrelated.txt")).unwrap(), "unrelated dirty local\n");

    let stash_after = std::process::Command::new(resolve_git_binary()).args(["rev-parse", "--verify", "refs/stash"]).current_dir(&repo_root).output().unwrap();
    assert_eq!(stash_before.stdout, stash_after.stdout, "pre-existing user stash must remain intact");
    assert!(!repo_root.join(".lokiro").join("merge_worktrees").exists(), "temp merge worktree should be cleaned up");
}

#[tokio::test]
async fn dirty_repo_overlapping_local_changes_return_structured_local_conflict_and_apply() {
    use lokiro_runtime::{LocalWipApplyOutcome, LocalWipPrepOutcome, MergeConflictKind, MergeWorktreeOutcome};

    let temp = TempDirGuard::new("wt-dirty-overlap");
    let repo_root = temp.path.join("repo");
    std::fs::create_dir_all(&repo_root).unwrap();

    run_git_cmd(&repo_root, &["init", "-b", "main"]).await;
    run_git_cmd(&repo_root, &["config", "user.email", "test@lokiro.local"]).await;
    run_git_cmd(&repo_root, &["config", "user.name", "Lokiro Tester"]).await;

    std::fs::write(repo_root.join("shared.rs"), "fn main() {\n    println!(\"base\");\n}\n").unwrap();
    std::fs::write(repo_root.join("unrelated.txt"), "base\n").unwrap();
    run_git_cmd(&repo_root, &["add", "-A"]).await;
    run_git_cmd(&repo_root, &["commit", "-m", "init"]).await;

    let mgr = WorktreeManager::new();
    let wt = mgr.create_worktree(&repo_root, "run-wip", "task-1", Some("main")).await.unwrap();
    let wt_sib = mgr.create_worktree(&repo_root, "run-wip", "task-sib", Some("main")).await.unwrap();

    // Branch edits shared.rs AND adds untracked_overlap.txt.
    std::fs::write(wt.worktree_path.join("shared.rs"), "fn main() {\n    println!(\"branch\");\n}\n").unwrap();
    std::fs::write(wt.worktree_path.join("untracked_overlap.txt"), "branch untracked\n").unwrap();
    mgr.commit_worktree_changes(&wt.worktree_path, "feat: branch edits").await.unwrap();

    // Sibling commits disjoint file to test disjoint concurrent HEAD advance optimization.
    std::fs::write(wt_sib.worktree_path.join("disjoint.txt"), "from sibling\n").unwrap();
    mgr.commit_worktree_changes(&wt_sib.worktree_path, "feat: disjoint sibling").await.unwrap();

    // Local dirty edits overlap both shared.rs and untracked_overlap.txt, plus unrelated.txt.
    std::fs::write(repo_root.join("shared.rs"), "fn main() {\n    println!(\"local\");\n}\n").unwrap();
    std::fs::write(repo_root.join("untracked_overlap.txt"), "local untracked\n").unwrap();
    std::fs::write(repo_root.join("unrelated.txt"), "local unrelated\n").unwrap();

    let details = match mgr.merge_worktree_to_base_detailed(&repo_root, &wt.branch, "main").await.unwrap() {
        MergeWorktreeOutcome::Conflict(d) => d,
        other => panic!("expected LocalWorkingTree conflict, got {other:?}"),
    };
    assert_eq!(details.conflict_kind, MergeConflictKind::LocalWorkingTree);
    let paths: Vec<&str> = details.conflicted_files.iter().map(|f| f.path.as_str()).collect();
    assert!(paths.contains(&"shared.rs"), "expected shared.rs in {paths:?}");
    assert!(paths.contains(&"untracked_overlap.txt"), "expected untracked_overlap.txt in {paths:?}");
    assert!(details.local_diff_excerpt.as_deref().is_some_and(|s| s.contains("local")));

    // Prepare isolated local-WIP worktree.
    let mut prep = match mgr.prepare_local_wip_conflict_worktree(&repo_root, &wt.branch, "main", "run-wip", "task-1").await.unwrap() {
        LocalWipPrepOutcome::Prepared(p) => p,
        other => panic!("expected Prepared, got {other:?}"),
    };
    assert!(prep.worktree_path.starts_with(repo_root.join(".lokiro").join("merge_worktrees")));
    // Verify list_lokiro_worktrees ignores .lokiro/merge_worktrees!
    let listed = mgr.list_lokiro_worktrees(&repo_root).await.unwrap();
    assert!(listed.iter().all(|e| !e.worktree_path.as_ref().is_some_and(|p| p.to_string_lossy().contains("merge_worktrees"))));

    // Resolve conflicts inside isolated worktree.
    std::fs::write(prep.worktree_path.join("shared.rs"), "fn main() {\n    println!(\"local\");\n    println!(\"branch\");\n}\n").unwrap();
    std::fs::write(prep.worktree_path.join("untracked_overlap.txt"), "local untracked\nbranch untracked\n").unwrap();

    // Test LocalFilesChanged optimistic guard.
    let saved_unrelated = std::fs::read_to_string(repo_root.join("shared.rs")).unwrap();
    std::fs::write(repo_root.join("shared.rs"), "fn main() {\n    println!(\"local modified mid-flight\");\n}\n").unwrap();
    let changed = mgr.apply_resolved_local_wip_conflict(&prep).await.unwrap();
    assert!(matches!(changed, LocalWipApplyOutcome::LocalFilesChanged { .. }), "expected LocalFilesChanged, got {changed:?}");
    std::fs::write(repo_root.join("shared.rs"), &saved_unrelated).unwrap();

    // Test disjoint concurrent HEAD advance optimization by merging wt_sib onto main.
    assert!(matches!(mgr.merge_worktree_to_base_detailed(&repo_root, &wt_sib.branch, "main").await.unwrap(), MergeWorktreeOutcome::Merged { .. }));
    let applied = mgr.apply_resolved_local_wip_conflict(&prep).await.unwrap();
    assert!(matches!(applied, LocalWipApplyOutcome::Merged { .. }), "expected disjoint rebase apply to merge, got {applied:?}");

    let final_shared = std::fs::read_to_string(repo_root.join("shared.rs")).unwrap();
    assert!(final_shared.contains("local") && final_shared.contains("branch"), "got: {final_shared}");
    let final_untracked = std::fs::read_to_string(repo_root.join("untracked_overlap.txt")).unwrap();
    assert!(final_untracked.contains("local untracked") && final_untracked.contains("branch untracked"), "got: {final_untracked}");
    assert_eq!(std::fs::read_to_string(repo_root.join("unrelated.txt")).unwrap(), "local unrelated\n");
    assert_eq!(std::fs::read_to_string(repo_root.join("disjoint.txt")).unwrap(), "from sibling\n");
    assert!(!prep.worktree_path.exists());
    // Ensure prep isn't accidentally kept live
    prep.conflicted_paths.clear();
}

#[tokio::test]
async fn dirty_repo_with_branch_conflict_surfaces_branch_conflict_first() {
    use lokiro_runtime::{MergeConflictKind, MergeWorktreeOutcome};

    let temp = TempDirGuard::new("wt-dirty-branch-first");
    let repo_root = temp.path.join("repo");
    std::fs::create_dir_all(&repo_root).unwrap();

    run_git_cmd(&repo_root, &["init", "-b", "main"]).await;
    run_git_cmd(&repo_root, &["config", "user.email", "test@lokiro.local"]).await;
    run_git_cmd(&repo_root, &["config", "user.name", "Lokiro Tester"]).await;

    std::fs::write(repo_root.join("shared.txt"), "base\n").unwrap();
    run_git_cmd(&repo_root, &["add", "-A"]).await;
    run_git_cmd(&repo_root, &["commit", "-m", "init"]).await;

    let mgr = WorktreeManager::new();
    let wt_a = mgr.create_worktree(&repo_root, "run-bf", "task-a", Some("main")).await.unwrap();
    let wt_b = mgr.create_worktree(&repo_root, "run-bf", "task-b", Some("main")).await.unwrap();

    std::fs::write(wt_a.worktree_path.join("shared.txt"), "from A\n").unwrap();
    mgr.commit_worktree_changes(&wt_a.worktree_path, "feat: A").await.unwrap();
    assert!(matches!(mgr.merge_worktree_to_base_detailed(&repo_root, &wt_a.branch, "main").await.unwrap(), MergeWorktreeOutcome::Merged { .. }));

    std::fs::write(wt_b.worktree_path.join("shared.txt"), "from B\n").unwrap();
    mgr.commit_worktree_changes(&wt_b.worktree_path, "feat: B").await.unwrap();

    // Dirty main on shared.txt too; branch conflict vs committed A must surface first.
    std::fs::write(repo_root.join("shared.txt"), "local dirty\n").unwrap();

    let details = match mgr.merge_worktree_to_base_detailed(&repo_root, &wt_b.branch, "main").await.unwrap() {
        MergeWorktreeOutcome::Conflict(d) => d,
        other => panic!("expected BranchConflict, got {other:?}"),
    };
    assert_eq!(details.conflict_kind, MergeConflictKind::BranchConflict);
    assert_eq!(details.conflicted_files[0].path, "shared.txt");
    assert_eq!(std::fs::read_to_string(repo_root.join("shared.txt")).unwrap(), "local dirty\n");
}

#[tokio::test]
async fn prepare_conflict_resolution_worktree_checkpoints_dirty_task_worktree() {
    let temp = TempDirGuard::new("wt-dirty-task-wt");
    let repo_root = temp.path.join("repo");
    std::fs::create_dir_all(&repo_root).unwrap();

    run_git_cmd(&repo_root, &["init", "-b", "main"]).await;
    run_git_cmd(&repo_root, &["config", "user.email", "test@lokiro.local"]).await;
    run_git_cmd(&repo_root, &["config", "user.name", "Lokiro Tester"]).await;

    std::fs::write(repo_root.join("shared.txt"), "base\n").unwrap();
    run_git_cmd(&repo_root, &["add", "-A"]).await;
    run_git_cmd(&repo_root, &["commit", "-m", "init"]).await;

    let mgr = WorktreeManager::new();
    let wt_a = mgr.create_worktree(&repo_root, "run-dwt", "task-a", Some("main")).await.unwrap();
    let wt_b = mgr.create_worktree(&repo_root, "run-dwt", "task-b", Some("main")).await.unwrap();

    std::fs::write(wt_a.worktree_path.join("shared.txt"), "from A\n").unwrap();
    mgr.commit_worktree_changes(&wt_a.worktree_path, "feat: A").await.unwrap();
    mgr.merge_worktree_to_base(&repo_root, &wt_a.branch, "main").await.unwrap();

    // Leave uncommitted edits in task B's worktree!
    std::fs::write(wt_b.worktree_path.join("shared.txt"), "from B uncommitted\n").unwrap();

    let unmerged = mgr.prepare_conflict_resolution_worktree(&wt_b.worktree_path, "main").await.expect("should auto-checkpoint dirty worktree and prepare merge");
    assert_eq!(unmerged, vec!["shared.txt".to_string()]);
    let content = std::fs::read_to_string(wt_b.worktree_path.join("shared.txt")).unwrap();
    assert!(content.contains("<<<<<<<") && content.contains("from B uncommitted") && content.contains("from A"));
}

#[test]
fn antigravity_models_parse_flexible_payloads_and_cli_output() {
    // 1. Standard ListModels payload with explicit fields, aliases, and deprecated flag
    let list_models_payload = json!({
        "models": [
            {
                "id": "gemini-4-helium-high",
                "displayName": "Gemini 4 Helium (High)",
                "description": "Next-gen Helium reasoning model",
                "tier": "pro",
                "defaultEffort": "high",
                "supportedEfforts": ["low", "medium", "high", "xhigh"],
                "aliases": ["helium-high"],
                "isDefault": true,
                "deprecated": false
            },
            {
                "id": "gemini-3.5-legacy-flash",
                "label": "Gemini 3.5 Legacy Flash",
                "deprecated": true
            }
        ]
    });
    let parsed_list = parse_antigravity_models_response(&list_models_payload);
    assert_eq!(parsed_list.len(), 2);
    assert_eq!(parsed_list[0].id, "gemini-4-helium-high");
    assert_eq!(parsed_list[0].label, "Gemini 4 Helium (High)");
    assert_eq!(parsed_list[0].tier, AntigravityModelTier::Pro);
    assert_eq!(parsed_list[0].default_effort, ReasoningEffort::High);
    assert_eq!(
        parsed_list[0].supported_efforts,
        vec![ReasoningEffort::Low, ReasoningEffort::Medium, ReasoningEffort::High, ReasoningEffort::XHigh]
    );
    assert!(parsed_list[0].is_default);
    assert!(!parsed_list[0].deprecated);
    assert!(parsed_list[0].matches("helium-high"));
    assert!(parsed_list[0].matches("antigravity/gemini-4-helium-high"));
    assert_eq!(parsed_list[1].tier, AntigravityModelTier::Flash);
    assert!(parsed_list[1].deprecated);

    // 2. cascadeModelConfigData.clientModelConfigs + defaultOverrideModelConfig + modelOrAlias
    let cascade_payload = json!({
        "userStatus": {
            "cascadeModelConfigData": {
                "clientModelConfigs": [
                    {
                        "label": "Orchestrator (Neon)",
                        "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M537" }
                    },
                    {
                        "label": "Gemini 4 Helium (XHigh)",
                        "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M610" }
                    },
                    {
                        "label": "Gemini 4 Neon (Low)",
                        "modelOrAlias": { "alias": "gemini-4-neon-low" }
                    },
                    {
                        "label": "Disabled Beta",
                        "modelOrAlias": { "model": "gemini-4-disabled" },
                        "disabled": true
                    }
                ],
                "defaultOverrideModelConfig": {
                    "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M610" }
                }
            }
        }
    });
    let parsed_cascade = parse_antigravity_models_response(&cascade_payload);
    assert_eq!(parsed_cascade.len(), 3, "disabled item must be filtered out: {parsed_cascade:?}");
    assert_eq!(parsed_cascade[0].id, "gemini-pro-orchestrator-neon");
    assert_eq!(parsed_cascade[0].label, "Orchestrator (Neon)");
    assert!(parsed_cascade[0].dynamic_model_routing);
    assert_eq!(parsed_cascade[0].cache_stable_model_id.as_deref(), Some("gemini-4-neon-high"));
    assert!(parsed_cascade[0].matches("MODEL_PLACEHOLDER_M537"));

    assert_eq!(parsed_cascade[1].id, "MODEL_PLACEHOLDER_M610");
    assert_eq!(parsed_cascade[1].label, "Gemini 4 Helium (XHigh)");
    assert_eq!(parsed_cascade[1].tier, AntigravityModelTier::Pro);
    assert_eq!(parsed_cascade[1].default_effort, ReasoningEffort::XHigh);
    assert!(parsed_cascade[1].is_default, "defaultOverrideModelConfig should mark matched model as default");

    assert_eq!(parsed_cascade[2].id, "gemini-4-neon-low");
    assert_eq!(parsed_cascade[2].tier, AntigravityModelTier::Pro);
    assert_eq!(parsed_cascade[2].default_effort, ReasoningEffort::Low);
    assert!(!parsed_cascade[2].is_default);

    // 3. items (with models/ prefix), availableModels (string array), and modelOptions
    let items_parsed = parse_antigravity_models_response(&json!({
        "items": [{ "name": "models/gemini-4-helium-medium", "displayName": "Gemini 4 Helium (Medium)" }]
    }));
    assert_eq!(items_parsed.len(), 1);
    assert_eq!(items_parsed[0].id, "gemini-4-helium-medium");
    assert_eq!(items_parsed[0].tier, AntigravityModelTier::Pro);
    assert_eq!(items_parsed[0].default_effort, ReasoningEffort::Medium);

    let avail_parsed = parse_antigravity_models_response(&json!({
        "availableModels": ["gemini-4-helium-high", "claude-haiku-5-low"]
    }));
    assert_eq!(avail_parsed.len(), 2);
    assert_eq!(avail_parsed[0].tier, AntigravityModelTier::Pro);
    assert_eq!(avail_parsed[1].tier, AntigravityModelTier::Flash);
    assert_eq!(avail_parsed[1].default_effort, ReasoningEffort::Low);

    let options_parsed = parse_antigravity_models_response(&json!({
        "modelOptions": [{ "id": "gemini-4-argon-xhigh", "label": "Gemini 4 Argon (XHigh)", "mapped_tier": "pro", "default_effort": "xhigh" }]
    }));
    assert_eq!(options_parsed.len(), 1);
    assert_eq!(options_parsed[0].id, "gemini-4-argon-xhigh");
    assert_eq!(options_parsed[0].default_effort, ReasoningEffort::XHigh);

    // 4. agy CLI output parsing (JSON and plain-text list, ignoring usage/header noise)
    let cli_json = parse_agy_cli_models_output(
        r#"{"models":[{"id":"gemini-4-helium-high","label":"Gemini 4 Helium (High)","isDefault":true}]}"#,
    );
    assert_eq!(cli_json.len(), 1);
    assert_eq!(cli_json[0].source, "agy_cli");
    assert!(cli_json[0].is_default);

    let cli_text = parse_agy_cli_models_output(
        "Available models:\n-----------------\n* gemini-4-helium-high  Gemini 4 Helium (High) (Default)\n| gemini-4-neon-low | Gemini 4 Neon (Low) |\n-h  Show help\nUsage: agy models [options]\n",
    );
    assert_eq!(cli_text.len(), 2, "cli_text={cli_text:?}");
    assert_eq!(cli_text[0].id, "gemini-4-helium-high");
    assert_eq!(cli_text[0].label, "Gemini 4 Helium (High)");
    assert!(cli_text[0].is_default);
    assert_eq!(cli_text[0].source, "agy_cli");
    assert_eq!(cli_text[1].id, "gemini-4-neon-low");
    assert_eq!(cli_text[1].label, "Gemini 4 Neon (Low)");
    assert!(!cli_text[1].is_default);

    // 5. Empty top-level `models: []` still falls through to nested `cascadeModelConfigData`,
    //    and standalone `defaultOverrideModelConfig` preserves its label/metadata.
    let nested_after_empty = parse_antigravity_models_response(&json!({
        "models": [],
        "cascadeModelConfigData": {
            "clientModelConfigs": [
                { "label": "Gemini 4 Helium (High)", "modelOrAlias": { "model": "gemini-4-helium-high" } }
            ]
        }
    }));
    assert_eq!(nested_after_empty.len(), 1);
    assert_eq!(nested_after_empty[0].id, "gemini-4-helium-high");

    let override_only = parse_antigravity_models_response(&json!({
        "defaultOverrideModelConfig": {
            "label": "Gemini 4 Helium Override",
            "modelOrAlias": { "model": "gemini-4-helium-high" }
        }
    }));
    assert_eq!(override_only.len(), 1);
    assert_eq!(override_only[0].id, "gemini-4-helium-high");
    assert_eq!(override_only[0].label, "Gemini 4 Helium Override");
    assert!(override_only[0].is_default);
}

#[test]
fn antigravity_dynamic_model_family_tier_effort_and_cache_stable_resolution() {
    // Helium family (newly added model family)
    let helium_high = AntigravityConversationAdapter::resolve_model_with_effort(Some("gemini-4-helium-high"), None);
    assert_eq!(helium_high.request_model, "gemini-4-helium-high");
    assert_eq!(helium_high.fallback_tier, AntigravityModelTier::Pro);
    assert_eq!(helium_high.effective_effort, ReasoningEffort::High);
    assert_eq!(infer_antigravity_tier_hint("gemini-4-helium-high"), Some(AntigravityModelTier::Pro));

    let helium_low = AntigravityConversationAdapter::resolve_model_with_effort(Some("antigravity/gemini-4-helium-low"), None);
    assert_eq!(helium_low.request_model, "gemini-4-helium-low");
    assert_eq!(helium_low.fallback_tier, AntigravityModelTier::Pro);
    assert_eq!(helium_low.effective_effort, ReasoningEffort::Low);

    let helium_xhigh = AntigravityConversationAdapter::resolve_model_with_effort(Some("gemini-4-helium-xhigh"), None);
    assert_eq!(helium_xhigh.fallback_tier, AntigravityModelTier::Pro);
    assert_eq!(helium_xhigh.effective_effort, ReasoningEffort::XHigh);

    // Neon / Carbon / Hydrogen / Argon families
    let neon_low = AntigravityConversationAdapter::resolve_model_with_effort(Some("gemini-4-neon-low"), None);
    assert_eq!(neon_low.request_model, "gemini-4-neon-low");
    assert_eq!(neon_low.fallback_tier, AntigravityModelTier::Pro);
    assert_eq!(neon_low.effective_effort, ReasoningEffort::Low);

    let argon_xhigh = AntigravityConversationAdapter::resolve_model_with_effort(Some("gemini-4-argon-xhigh"), None);
    assert_eq!(argon_xhigh.request_model, "gemini-4-argon-xhigh");
    assert_eq!(argon_xhigh.fallback_tier, AntigravityModelTier::Pro);
    assert_eq!(argon_xhigh.effective_effort, ReasoningEffort::XHigh);

    // Newer Gemini 4 concrete pro/flash/flash-lite models stay concrete while legacy 2.5 maps to tiers
    let g4_pro = AntigravityConversationAdapter::resolve_model_with_effort(Some("gemini-4-pro-high"), None);
    assert_eq!(g4_pro.request_model, "gemini-4-pro-high");
    assert_eq!(g4_pro.fallback_tier, AntigravityModelTier::Pro);
    assert_eq!(g4_pro.effective_effort, ReasoningEffort::High);

    let g4_pro_low = AntigravityConversationAdapter::resolve_model_with_effort(Some("gemini-4-pro-low"), None);
    assert_eq!(g4_pro_low.request_model, "gemini-4-pro-low");
    assert_eq!(g4_pro_low.fallback_tier, AntigravityModelTier::Pro);
    assert_eq!(g4_pro_low.effective_effort, ReasoningEffort::Low);

    let g4_lite_low = AntigravityConversationAdapter::resolve_model_with_effort(Some("gemini-4-lite-low"), None);
    assert_eq!(g4_lite_low.fallback_tier, AntigravityModelTier::FlashLite);
    assert_eq!(g4_lite_low.effective_effort, ReasoningEffort::Low);

    let g4_flash_lite = AntigravityConversationAdapter::resolve_model_with_effort(Some("gemini-4-flash-lite-low"), None);
    assert_eq!(g4_flash_lite.request_model, "gemini-4-flash-lite-low");
    assert_eq!(g4_flash_lite.fallback_tier, AntigravityModelTier::FlashLite);
    assert_eq!(g4_flash_lite.effective_effort, ReasoningEffort::Low);

    // Claude families & opaque MODEL_PLACEHOLDER_* IDs
    let claude_haiku = AntigravityConversationAdapter::resolve_model_with_effort(Some("claude-haiku-5-low"), None);
    assert_eq!(claude_haiku.fallback_tier, AntigravityModelTier::Flash);
    assert_eq!(claude_haiku.effective_effort, ReasoningEffort::Low);

    let claude_medium = AntigravityConversationAdapter::resolve_model_with_effort(Some("claude-5-medium"), None);
    assert_eq!(claude_medium.fallback_tier, AntigravityModelTier::Pro);
    assert_eq!(claude_medium.effective_effort, ReasoningEffort::Medium);

    let claude_opus = AntigravityConversationAdapter::resolve_model_with_effort(Some("claude-opus-6-xhigh"), None);
    assert_eq!(claude_opus.fallback_tier, AntigravityModelTier::Pro);
    assert_eq!(claude_opus.effective_effort, ReasoningEffort::XHigh);

    let placeholder = AntigravityConversationAdapter::resolve_model_with_effort(Some("MODEL_PLACEHOLDER_M610"), None);
    assert_eq!(placeholder.request_model, "MODEL_PLACEHOLDER_M610");
    assert_eq!(placeholder.fallback_tier, AntigravityModelTier::Pro);
    assert_eq!(placeholder.effective_effort, ReasoningEffort::High);

    // Dynamic orchestrator cache-stable resolution supports new families
    assert_eq!(
        AntigravityConversationAdapter::resolve_cache_stable_model(Some("gemini-pro-orchestrator-helium"), None).request_model,
        "gemini-4-helium-high"
    );
    assert_eq!(
        AntigravityConversationAdapter::resolve_cache_stable_model(Some("gemini-pro-orchestrator-hydrogen"), None).request_model,
        "gemini-4-hydrogen-high"
    );
    assert_eq!(
        AntigravityConversationAdapter::resolve_cache_stable_model(Some("gemini-4-helium-high"), None).request_model,
        "gemini-4-helium-high"
    );
}

#[tokio::test]
async fn antigravity_models_discovery_ls_rpc_fallback_ttl_cache_and_fingerprint_change() {
    use tokio::sync::Mutex;

    // Part 1: Mock LS ListModels + Connect header validation + TTL cache + force_refresh + fingerprint change
    {
        let phase = Arc::new(AtomicUsize::new(0));
        let hits = Arc::new(AtomicUsize::new(0));
        let phase_srv = Arc::clone(&phase);
        let hits_srv = Arc::clone(&hits);

        let (addr, srv) = spawn_http_json_mock(None, move |_idx, raw_req| {
            let phase_ref = Arc::clone(&phase_srv);
            let hits_ref = Arc::clone(&hits_srv);
            async move {
                hits_ref.fetch_add(1, Ordering::SeqCst);
                let lower_req = raw_req.to_ascii_lowercase();
                assert!(
                    raw_req.starts_with("POST /product.v1.ConversationService/ListModels "),
                    "unexpected request line: {raw_req}"
                );
                assert!(
                    lower_req.contains("connect-protocol-version: 1"),
                    "missing Connect-Protocol-Version header: {raw_req}"
                );
                assert!(
                    lower_req.contains("x-antigravity-csrf-token: csrf-models-live"),
                    "missing CSRF header: {raw_req}"
                );

                if phase_ref.load(Ordering::SeqCst) == 0 {
                    (
                        "200 OK",
                        json!({
                            "models": [
                                { "id": "gemini-4-helium-high", "displayName": "Gemini 4 Helium (High)", "isDefault": true },
                                { "id": "gemini-4-neon-low", "displayName": "Gemini 4 Neon (Low)" }
                            ]
                        }),
                    )
                } else {
                    (
                        "200 OK",
                        json!({
                            "models": [
                                { "id": "gemini-4-helium-high", "displayName": "Gemini 4 Helium (High)", "isDefault": true },
                                { "id": "gemini-4-neon-low", "displayName": "Gemini 4 Neon (Low)" },
                                { "id": "gemini-4-argon-xhigh", "displayName": "Gemini 4 Argon (XHigh)" }
                            ]
                        }),
                    )
                }
            }
        })
        .await;

        let adapter = AntigravityConversationAdapter::with_endpoint(
            format!("http://{addr}"),
            "csrf-models-live",
            None,
        );

        let cat1 = adapter.list_models(false).await.unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(cat1.source, "antigravity_ls");
        assert!(cat1.live_available);
        assert_eq!(cat1.default_model, "gemini-4-helium-high");
        assert_eq!(cat1.default_effort, ReasoningEffort::High);
        assert!(cat1.find_model("gemini-4-helium-high").is_some());
        assert!(cat1.find_model("gemini-4-neon-low").is_some());
        // Always preserves server-managed tier aliases (`pro`, `flash`, `flash_lite`)
        for tier_id in ["pro", "flash", "flash_lite"] {
            let tier_entry = cat1.find_model(tier_id).unwrap_or_else(|| panic!("missing tier {tier_id}"));
            assert!(tier_entry.is_abstract_tier);
        }

        // Warm TTL cache hit -> zero additional HTTP requests
        let cat2 = adapter.list_models(false).await.unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(cat2.fingerprint, cat1.fingerprint);

        // Forced refresh with unchanged models -> hits LS, keeps IDENTICAL fingerprint
        let cat3 = adapter.list_models(true).await.unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert_eq!(cat3.fingerprint, cat1.fingerprint);
        assert_eq!(
            cat3.fingerprint,
            compute_antigravity_models_fingerprint(&cat3.models, &cat3.default_model)
        );

        // Switch mock LS to publish a new model -> warm cache still returns old snapshot
        phase.store(1, Ordering::SeqCst);
        let cat_stale = adapter.list_models(false).await.unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert_eq!(cat_stale.fingerprint, cat1.fingerprint);
        assert!(cat_stale.find_model("gemini-4-argon-xhigh").is_none());

        // force_refresh=true picks up the newly added model and changes fingerprint
        let cat_updated = adapter.list_models(true).await.unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 3);
        assert!(cat_updated.find_model("gemini-4-argon-xhigh").is_some());
        assert_ne!(
            cat_updated.fingerprint, cat1.fingerprint,
            "fingerprint must change when mock LS updates available models"
        );

        // Explicit cache invalidation forces next non-forced call to hit LS
        invalidate_antigravity_models_cache();
        let cat_after_inv = adapter.list_models(false).await.unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 4);
        assert_eq!(cat_after_inv.fingerprint, cat_updated.fingerprint);

        srv.abort();
    }

    // Part 2: 404 unimplemented fallback across candidate methods -> succeeds on GetCascadeModelConfigData
    {
        let probed_paths = Arc::new(Mutex::new(Vec::<String>::new()));
        let probed_srv = Arc::clone(&probed_paths);

        let (addr, srv) = spawn_http_json_mock(None, move |_idx, raw_req| {
            let paths_ref = Arc::clone(&probed_srv);
            async move {
                let req_path = raw_req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("")
                    .to_string();
                paths_ref.lock().await.push(req_path.clone());
                if req_path == "/product.v1.ConversationService/GetCascadeModelConfigData" {
                    (
                        "200 OK",
                        json!({
                            "cascadeModelConfigData": {
                                "clientModelConfigs": [
                                    {
                                        "label": "Gemini 4 Helium (High)",
                                        "modelOrAlias": { "model": "gemini-4-helium-high" }
                                    },
                                    {
                                        "label": "Gemini 4 Neon (Low)",
                                        "modelOrAlias": { "alias": "gemini-4-neon-low" }
                                    }
                                ],
                                "defaultOverrideModelConfig": {
                                    "modelOrAlias": { "model": "gemini-4-helium-high" }
                                }
                            }
                        }),
                    )
                } else {
                    ("404 Not Found", json!({ "code": "unimplemented", "message": "unknown method" }))
                }
            }
        })
        .await;

        let cat = discover_antigravity_models(
            Some(&format!("http://{addr}")),
            Some("csrf-cascade"),
            None,
            true,
        )
        .await;
        assert_eq!(cat.source, "antigravity_ls");
        assert!(cat.live_available);
        assert_eq!(cat.default_model, "gemini-4-helium-high");
        assert!(cat.find_model("gemini-4-neon-low").is_some());
        assert_eq!(
            *probed_paths.lock().await,
            vec![
                "/product.v1.ConversationService/ListModels".to_string(),
                "/product.v1.ModelService/ListModels".to_string(),
                "/product.v1.ConversationService/GetModels".to_string(),
                "/product.v1.ConversationService/GetCascadeModelConfigData".to_string(),
            ]
        );
        srv.abort();
    }

    // Part 3: All 6 Connect methods return 404 unimplemented -> deterministic fallback to ANTIGRAVITY_MODEL_PRESETS
    {
        let probed_paths = Arc::new(Mutex::new(Vec::<String>::new()));
        let probed_srv = Arc::clone(&probed_paths);

        let (addr, srv) = spawn_http_json_mock(None, move |_idx, raw_req| {
            let paths_ref = Arc::clone(&probed_srv);
            async move {
                let req_path = raw_req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("")
                    .to_string();
                paths_ref.lock().await.push(req_path);
                ("404 Not Found", json!({ "code": "unimplemented", "message": "method not implemented" }))
            }
        })
        .await;

        let adapter = AntigravityConversationAdapter::with_endpoint(
            format!("http://{addr}"),
            "csrf-404",
            None,
        );
        let fallback = adapter.list_models(true).await.unwrap();
        assert_eq!(fallback.source, "static_fallback");
        assert!(!fallback.live_available);
        assert_eq!(fallback.default_model, DEFAULT_ANTIGRAVITY_MODEL);
        assert_eq!(fallback.default_effort, DEFAULT_ANTIGRAVITY_EFFORT);
        let fallback_ids: Vec<&str> = fallback.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(fallback_ids, antigravity_preset_model_ids());
        assert_eq!(fallback.fingerprint, AntigravityModelCatalog::static_fallback().fingerprint);
        assert_eq!(
            *probed_paths.lock().await,
            vec![
                "/product.v1.ConversationService/ListModels".to_string(),
                "/product.v1.ModelService/ListModels".to_string(),
                "/product.v1.ConversationService/GetModels".to_string(),
                "/product.v1.ConversationService/GetCascadeModelConfigData".to_string(),
                "/product.v1.ConversationService/GetModelConfig".to_string(),
                "/product.v1.ConversationService/GetUserStatus".to_string(),
            ]
        );
        srv.abort();
    }

    // Part 4: Source 3 optional local non-secret catalog metadata & None isolation
    {
        let tmp = TempDirGuard::new("lokiro-agy-local-models");
        let cfg_dir = tmp.path.join("config");
        let proj_dir = cfg_dir.join("projects");
        std::fs::create_dir_all(&proj_dir).unwrap();
        std::fs::write(
            cfg_dir.join("models.json"),
            json!({
                "models": [
                    { "id": "gemini-4-helium-xhigh", "label": "Gemini 4 Helium (XHigh)", "isDefault": true }
                ]
            })
            .to_string(),
        )
        .unwrap();

        let isolated = discover_antigravity_models(None, None, None, true).await;
        assert_eq!(isolated.source, "static_fallback");
        assert!(!isolated.live_available);

        let local_paths = LocalProjectDiscoveryPaths {
            antigravity_projects_dirs: vec![proj_dir],
            antigravity_summaries_dbs: vec![],
            codex_homes: vec![],
        };
        let local_cat = discover_antigravity_models(None, None, Some(&local_paths), true).await;
        assert_eq!(local_cat.source, "local_config");
        assert!(local_cat.live_available);
        assert_eq!(local_cat.default_model, "gemini-4-helium-xhigh");
        assert_eq!(local_cat.default_effort, ReasoningEffort::XHigh);
        assert!(local_cat.find_model("pro").is_some());
        assert!(local_cat.find_model("flash").is_some());
        assert!(local_cat.find_model("flash_lite").is_some());
    }

    // Part 5: LOKIRO_ANTIGRAVITY_MODELS_CACHE_TTL_SECS=0 disables caching
    {
        static TTL_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _guard = TTL_ENV_LOCK.lock().await;

        struct EnvRestoreGuard(Option<String>);
        impl Drop for EnvRestoreGuard {
            fn drop(&mut self) {
                unsafe {
                    match self.0.as_ref() {
                        Some(prev) => std::env::set_var("LOKIRO_ANTIGRAVITY_MODELS_CACHE_TTL_SECS", prev),
                        None => std::env::remove_var("LOKIRO_ANTIGRAVITY_MODELS_CACHE_TTL_SECS"),
                    }
                }
            }
        }
        let _restore = EnvRestoreGuard(std::env::var("LOKIRO_ANTIGRAVITY_MODELS_CACHE_TTL_SECS").ok());
        unsafe { std::env::remove_var("LOKIRO_ANTIGRAVITY_MODELS_CACHE_TTL_SECS"); }
        assert_eq!(antigravity_models_cache_ttl(), DEFAULT_ANTIGRAVITY_MODELS_CACHE_TTL);

        unsafe { std::env::set_var("LOKIRO_ANTIGRAVITY_MODELS_CACHE_TTL_SECS", "0"); }
        assert_eq!(antigravity_models_cache_ttl(), Duration::ZERO);

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);
        let (addr, srv) = spawn_http_json_mock(None, move |_idx, _req| {
            let hits_ref = Arc::clone(&hits_srv);
            async move {
                hits_ref.fetch_add(1, Ordering::SeqCst);
                ("200 OK", json!({ "models": [{ "id": "gemini-4-helium-high" }] }))
            }
        })
        .await;

        let url = format!("http://{addr}");
        let _ = discover_antigravity_models(Some(&url), Some("csrf-zero-ttl"), None, false).await;
        let _ = discover_antigravity_models(Some(&url), Some("csrf-zero-ttl"), None, false).await;
        assert_eq!(hits.load(Ordering::SeqCst), 2, "TTL=0 must bypass cache on every call");
        srv.abort();
    }
}

#[tokio::test]
async fn antigravity_capture_waiting_for_user_returns_structured_outcome_without_send_message() {
    for waiting_state in [
        "RUN_STATE_WAITING_FOR_USER",
        "RUN_STATE_AWAITING_INPUT",
        "RUN_STATE_INPUT_REQUIRED",
    ] {
        let brain = TempDirGuard::new("lokiro-agy-wait-capture");
        let conv_id = format!("conv-cap-{}", waiting_state.to_ascii_lowercase());
        let log_dir = brain.path.join(&conv_id).join(".system_generated").join("logs");
        std::fs::create_dir_all(&log_dir).unwrap();
        let expected_question = format!("Clarification needed ({waiting_state}): keep SQLite default sequential?");
        std::fs::write(
            log_dir.join("transcript.jsonl"),
            format!(
                "{{\"step_index\":0,\"type\":\"PLANNER_RESPONSE\",\"role\":\"assistant\",\"response\":{}}}\n",
                serde_json::to_string(&expected_question).unwrap()
            ),
        )
        .unwrap();

        let (listener, addr) = bind_mock().await;
        let conv_id_srv = conv_id.clone();
        let state_srv = waiting_state.to_string();
        let srv = tokio::spawn(async move {
            let mut paths = Vec::new();
            // CreateConversation -> GetConversation (poll 1) -> GetConversation (poll 2 -> hits max_polls=2)
            for i in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (path, _body) = read_http_request(&mut sock).await;
                paths.push(path);
                let resp = if i == 0 {
                    json!({ "conversation": { "id": conv_id_srv, "state": { "runState": "RUN_STATE_RUNNING", "summary": "" } } })
                } else {
                    json!({ "conversation": { "id": conv_id_srv, "state": { "runState": state_srv, "summary": "Waiting for user confirmation" } } })
                };
                write_http_json(&mut sock, "200 OK", &resp).await;
            }
            paths
        });

        let adapter = AntigravityConversationAdapter::with_endpoint(format!("http://{addr}"), "csrf-cap", None)
            .with_brain_dir(&brain.path)
            .with_poll_interval(Duration::from_millis(10))
            .with_waiting_state_max_polls(2);
        let task = sample_task("t-wait-cap", vec!["crates/**"], IsolationMode::GitWorktree);
        let mut ctx = sample_ctx(PathBuf::from("."), task);
        ctx.metadata = json!({ "capture_waiting_for_user": true });
        let (tx, mut rx) = mpsc::channel(32);

        let outcome = adapter.execute(ctx, tx).await.expect("capture_waiting_for_user must return structured outcome");
        assert_eq!(outcome.summary, expected_question);
        let raw = outcome.raw_output.expect("raw_output");
        assert_eq!(raw["waiting_for_user"], json!(true));
        assert_eq!(raw["waiting_run_state"], json!(waiting_state));
        assert_eq!(raw["assistant_text"], json!(expected_question));
        assert_eq!(raw["conversation_id"], json!(conv_id));

        let mut final_conv_state = None;
        while let Ok(evt) = rx.try_recv() {
            if let AdapterEvent::ConversationState { run_state, .. } = evt {
                final_conv_state = Some(run_state);
            }
        }
        assert_eq!(final_conv_state.as_deref(), Some(waiting_state));

        let paths = srv.await.unwrap();
        assert!(!paths.iter().any(|p| p.ends_with("/SendMessage")), "must not probe undocumented SendMessage: {paths:?}");
    }

    // Non-capturable RUN_STATE_PAUSED still fails even if capture_waiting_for_user == true.
    {
        let (listener, addr) = bind_mock().await;
        let srv = tokio::spawn(async move {
            for i in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let _ = read_http_request(&mut sock).await;
                let resp = if i == 0 {
                    json!({ "conversation": { "id": "conv-paused-1", "state": { "runState": "RUN_STATE_RUNNING", "summary": "" } } })
                } else {
                    json!({ "conversation": { "id": "conv-paused-1", "state": { "runState": "RUN_STATE_PAUSED", "summary": "Paused" } } })
                };
                write_http_json(&mut sock, "200 OK", &resp).await;
            }
        });

        let adapter = AntigravityConversationAdapter::with_endpoint(format!("http://{addr}"), "csrf-paused", None)
            .with_poll_interval(Duration::from_millis(10))
            .with_waiting_state_max_polls(2);
        let task = sample_task("t-paused", vec!["crates/**"], IsolationMode::SharedLock);
        let mut ctx = sample_ctx(PathBuf::from("."), task);
        ctx.metadata = json!({ "capture_waiting_for_user": true });
        let (tx, _rx) = mpsc::channel(16);
        let err = adapter.execute(ctx, tx).await.expect_err("RUN_STATE_PAUSED must still fail");
        assert!(err.to_string().contains("RUN_STATE_PAUSED"), "{err}");
        srv.await.unwrap();
    }
}

#[tokio::test]
async fn antigravity_resume_fallback_context_enriches_bounded_history_and_incremental_notes() {
    use lokiro_core::{DialogueTriageAction, IncrementalDialogueNote};
    use lokiro_runtime::format_prior_conversation_fallback_context;

    // 1. Pure formatter bounds long conversation_history and includes incremental notes even without prior transcript.
    let now = chrono::Utc::now();
    let long_history: Vec<ConversationTurn> = (0..8)
        .map(|i| ConversationTurn {
            role: if i % 2 == 0 { "user" } else { "assistant" }.to_string(),
            text: format!("Turn {i} details: {}", "x".repeat(320)),
        })
        .collect();
    let note = IncrementalDialogueNote {
        id: "n-1".to_string(),
        run_id: Some("run-sw-1".to_string()),
        source_task_id: Some("t1".to_string()),
        target_task_id: Some("t2".to_string()),
        conversation_id: Some("conv-prev-1".to_string()),
        action: DialogueTriageAction::AppendIncrementalContext,
        content: "Keep default execution_mode as sequential_single_window.".to_string(),
        rationale: Some("Confirmed by user directive".to_string()),
        author: "orchestrator".to_string(),
        applied: false,
        created_at: now,
        applied_at: None,
    };
    let meta = json!({
        "fallback_history_token_budget": 180,
        "fallback_incremental_token_budget": 120,
        "incremental_dialogue_notes": [note],
        "previous_working_dir": "/tmp/wt-task-1"
    });
    let formatted = format_prior_conversation_fallback_context(
        "conv-prev-1",
        None,
        &long_history,
        &meta,
        Some(std::path::Path::new("/tmp/wt-task-2")),
    )
    .expect("fallback context must be emitted even without transcript when history/notes exist");
    assert!(formatted.contains("conv-prev-1"), "formatted={formatted}");
    assert!(formatted.contains("### Recent Conversation Turns"), "formatted={formatted}");
    assert!(formatted.contains("Turn 7 details:"), "must retain latest turn: {formatted}");
    assert!(formatted.contains("### Incremental Dialogue Context"), "formatted={formatted}");
    assert!(formatted.contains("Keep default execution_mode as sequential_single_window."), "formatted={formatted}");
    assert!(formatted.contains("/tmp/wt-task-1") && formatted.contains("/tmp/wt-task-2"), "formatted={formatted}");
    assert!(
        lokiro_core::estimate_tokens(&formatted) <= 420,
        "fallback context should remain tightly token-bounded, got {} tokens",
        lokiro_core::estimate_tokens(&formatted)
    );

    // 2. End-to-end Resume on RUN_STATE_IDLE injects bounded history + incremental notes into CreateConversation without probing SendMessage.
    let (listener, addr) = bind_mock().await;
    let srv = tokio::spawn(async move {
        let mut paths = Vec::new();
        let mut sent_prompt = None;
        for i in 0..3 {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (path, body) = read_http_request(&mut sock).await;
            paths.push(path);
            match i {
                0 => {
                    write_http_json(
                        &mut sock,
                        "200 OK",
                        &json!({ "conversation": { "id": "conv-prev-sw", "state": { "runState": "RUN_STATE_IDLE", "summary": "New Conversation" } } }),
                    )
                    .await;
                }
                1 => {
                    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
                    sent_prompt = parsed["prompt"][0]["text"].as_str().map(ToString::to_string);
                    write_http_json(
                        &mut sock,
                        "200 OK",
                        &json!({ "conversation": { "id": "conv-next-sw", "state": { "runState": "RUN_STATE_RUNNING", "summary": "" } } }),
                    )
                    .await;
                }
                _ => {
                    write_http_json(
                        &mut sock,
                        "200 OK",
                        &json!({ "conversation": { "id": "conv-next-sw", "state": { "runState": "RUN_STATE_IDLE", "summary": "Continued cleanly" } } }),
                    )
                    .await;
                }
            }
        }
        (paths, sent_prompt)
    });

    let adapter = AntigravityConversationAdapter::with_endpoint(format!("http://{addr}"), "csrf-sw", None)
        .with_poll_interval(Duration::from_millis(10));
    let task = sample_task("t-sw-2", vec!["crates/**"], IsolationMode::GitWorktree);
    let mut ctx = sample_ctx(PathBuf::from("/tmp/wt-task-2"), task);
    ctx.prompt = "Execute task 2 in single window".to_string();
    ctx.conversation_history = vec![
        ConversationTurn { role: "user".to_string(), text: "Task 1: define ExecutionMode".to_string() },
        ConversationTurn { role: "assistant".to_string(), text: "Defined ExecutionMode::SequentialSingleWindow".to_string() },
    ];
    ctx.metadata = json!({
        "incremental_context": "Carry forward migration version 15 requirement",
        "previous_working_dir": "/tmp/wt-task-1"
    });
    ctx.session_continuation = Some(SessionContinuation::Resume { session_id: "conv-prev-sw".to_string() });
    let (tx, _rx) = mpsc::channel(32);

    let out = adapter.execute(ctx, tx).await.expect("resume fallback with history & incremental context");
    assert_eq!(out.summary, "Continued cleanly");
    let (paths, sent_prompt) = srv.await.unwrap();
    assert!(!paths.iter().any(|p| p.ends_with("/SendMessage")), "must not probe undocumented SendMessage: {paths:?}");
    let prompt_str = sent_prompt.expect("CreateConversation prompt");
    assert!(prompt_str.contains("Task 1: define ExecutionMode"), "prompt={prompt_str}");
    assert!(prompt_str.contains("Defined ExecutionMode::SequentialSingleWindow"), "prompt={prompt_str}");
    assert!(prompt_str.contains("Carry forward migration version 15 requirement"), "prompt={prompt_str}");
    assert!(prompt_str.contains("/tmp/wt-task-1") && prompt_str.contains("/tmp/wt-task-2"), "prompt={prompt_str}");
}

#[tokio::test]
async fn cross_task_single_window_resume_preserves_conversation_id_and_workdir_switch() {
    use lokiro_runtime::find_binary_in_path;

    static SINGLE_WINDOW_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _env_guard = SINGLE_WINDOW_ENV_LOCK.lock().await;
    unsafe {
        std::env::set_var("OPENAI_API_KEY", "test-openai-sw-key");
        std::env::set_var("GEMINI_API_KEY", "test-gemini-sw-key");
    }

    let tmp = TempDirGuard::new("lokiro-single-window-resume");
    let wt1 = tmp.path.join("wt-task-1");
    let wt2 = tmp.path.join("wt-task-2");
    std::fs::create_dir_all(&wt1).unwrap();
    std::fs::create_dir_all(&wt2).unwrap();

    // 1. CodexAppServerAdapter & CodexExecAdapter end-to-end cross-task Resume across wt1 -> wt2.
    if let Some(node_bin) = find_binary_in_path("node") {
        let script_path = tmp.path.join("fake_codex_sw.js");
        std::fs::write(
            &script_path,
            r#"
const readline = require('readline');
const args = process.argv.slice(2);
if (args[0] === 'exec') {
  let stdinData = '';
  process.stdin.setEncoding('utf8');
  process.stdin.on('data', c => { stdinData += c; });
  process.stdin.on('end', () => {
    const isResume = args[1] === 'resume';
    if (!isResume) {
      console.log(JSON.stringify({ type: 'thread.started', thread_id: 'th-exec-sw-42' }));
    }
    // Intentionally omit thread.started on resume to verify adapter retains resumed conversation_id!
    console.log(JSON.stringify({
      type: 'item.completed',
      item: { type: 'agent_message', text: `mode=${isResume ? 'resume' : 'fresh'}|cwd=${process.cwd()}|args=${args.join(' ')}|prompt=${stdinData.trim()}` }
    }));
    console.log(JSON.stringify({ type: 'turn.completed', usage: { input_tokens: 10, output_tokens: 5 } }));
  });
} else if (args[0] === 'app-server') {
  const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
  let resumedFrom = null;
  let threadCwd = '';
  rl.on('line', (line) => {
    if (!line.trim()) return;
    const msg = JSON.parse(line);
    if (msg.method === 'initialize') {
      console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { userAgent: 'fake-codex/sw' } }));
    } else if (msg.method === 'thread/start') {
      threadCwd = msg.params?.cwd || '';
      console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { thread: { id: 'th-app-sw-77' }, model: 'gpt-6.3-astra' } }));
    } else if (msg.method === 'thread/resume') {
      resumedFrom = msg.params?.threadId || '';
      threadCwd = msg.params?.cwd || '';
      // Intentionally omit thread.id from response to verify fallback to resumed session_id!
      console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { model: 'gpt-6.3-astra' } }));
    } else if (msg.method === 'turn/start') {
      const promptText = msg.params?.input?.[0]?.text || '';
      console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { turn: { id: 'turn-sw', status: 'inProgress', items: [] } } }));
      console.log(JSON.stringify({
        jsonrpc: '2.0', method: 'item/agentMessage/delta',
        params: { delta: `tid=${msg.params?.threadId}|resumed=${resumedFrom || 'none'}|paramCwd=${threadCwd}|procCwd=${process.cwd()}|prompt=${promptText}` }
      }));
      console.log(JSON.stringify({
        jsonrpc: '2.0', method: 'turn/completed',
        params: { threadId: msg.params?.threadId, turn: { id: 'turn-sw', status: 'completed', items: [], error: null } }
      }));
    }
  });
}
"#,
        )
        .unwrap();

        #[cfg(windows)]
        let shim_path = {
            let cmd_path = tmp.path.join("fake_codex_sw.cmd");
            std::fs::write(
                &cmd_path,
                format!("@echo off\r\n\"{}\" \"{}\" %*\r\n", node_bin.display(), script_path.display()),
            )
            .unwrap();
            cmd_path
        };
        #[cfg(not(windows))]
        let shim_path = {
            use std::os::unix::fs::PermissionsExt;
            let sh_path = tmp.path.join("fake_codex_sw.sh");
            std::fs::write(
                &sh_path,
                format!("#!/bin/sh\nexec \"{}\" \"{}\" \"$@\"\n", node_bin.display(), script_path.display()),
            )
            .unwrap();
            let mut perms = std::fs::metadata(&sh_path).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&sh_path, perms).unwrap();
            sh_path
        };
        let shim_str = shim_path.to_string_lossy().into_owned();

        // 1A. CodexAppServerAdapter: Task 1 (wt1) -> Task 2 Resume (wt2) retains thread id + switches cwd.
        let app = CodexAppServerAdapter::new(&shim_str);
        let t1 = sample_task("t-app-1", vec!["crates/lokiro-core/**"], IsolationMode::GitWorktree);
        let mut ctx1 = sample_ctx(wt1.clone(), t1);
        ctx1.prompt = "Task 1 work".to_string();
        let (tx1, _rx1) = mpsc::channel(32);
        let out1 = app.execute(ctx1, tx1).await.expect("app-server turn 1");
        let conv_id_1 = out1.raw_output.as_ref().unwrap()["conversation_id"].as_str().unwrap().to_string();
        assert_eq!(conv_id_1, "th-app-sw-77");

        let t2 = sample_task("t-app-2", vec!["crates/lokiro-store/**"], IsolationMode::GitWorktree);
        let mut ctx2 = sample_ctx(wt2.clone(), t2);
        ctx2.prompt = "Task 2 work".to_string();
        ctx2.session_continuation = Some(SessionContinuation::Resume { session_id: conv_id_1.clone() });
        ctx2.metadata = json!({ "previous_working_dir": wt1.to_string_lossy() });
        let (tx2, _rx2) = mpsc::channel(32);
        let out2 = app.execute(ctx2, tx2).await.expect("app-server turn 2 resume");
        let conv_id_2 = out2.raw_output.as_ref().unwrap()["conversation_id"].as_str().unwrap().to_string();
        assert_eq!(conv_id_2, conv_id_1, "CodexAppServerAdapter must preserve conversation_id across tasks");
        assert!(out2.summary.contains("resumed=th-app-sw-77"), "summary={}", out2.summary);
        assert!(out2.summary.contains("wt-task-2"), "expected switched cwd in summary: {}", out2.summary);
        assert!(
            out2.summary.contains("[Working Directory Switched:"),
            "expected working directory switch header in resumed prompt: {}",
            out2.summary
        );

        // 1B. CodexExecAdapter: Task 1 (wt1) -> Task 2 exec resume (wt2) retains thread id + switches cwd.
        let exec = CodexExecAdapter::new(&shim_str);
        let et1 = sample_task("t-exec-1", vec!["crates/lokiro-core/**"], IsolationMode::GitWorktree);
        let mut ectx1 = sample_ctx(wt1.clone(), et1);
        ectx1.prompt = "Exec task 1".to_string();
        let (etx1, _erx1) = mpsc::channel(32);
        let eout1 = exec.execute(ectx1, etx1).await.expect("codex exec turn 1");
        let econv1 = eout1.raw_output.as_ref().unwrap()["conversation_id"].as_str().unwrap().to_string();
        assert_eq!(econv1, "th-exec-sw-42");

        let et2 = sample_task("t-exec-2", vec!["crates/lokiro-store/**"], IsolationMode::GitWorktree);
        let mut ectx2 = sample_ctx(wt2.clone(), et2);
        ectx2.prompt = "Exec task 2".to_string();
        ectx2.session_continuation = Some(SessionContinuation::Resume { session_id: econv1.clone() });
        ectx2.metadata = json!({ "previous_working_dir": wt1.to_string_lossy() });
        let (etx2, _erx2) = mpsc::channel(32);
        let eout2 = exec.execute(ectx2, etx2).await.expect("codex exec turn 2 resume");
        let econv2 = eout2.raw_output.as_ref().unwrap()["conversation_id"].as_str().unwrap().to_string();
        assert_eq!(econv2, econv1, "CodexExecAdapter must preserve conversation_id across exec resume");
        assert!(eout2.summary.contains("mode=resume"), "summary={}", eout2.summary);
        assert!(eout2.summary.contains("wt-task-2"), "expected switched cwd: {}", eout2.summary);
        assert!(
            eout2.summary.contains("[Working Directory Switched:"),
            "expected working directory switch header: {}",
            eout2.summary
        );
    }

    // 2. CodexApiAdapter: multi-task previous_response_id chain + working_dir switch + response_id fallback.
    {
        let (listener, addr) = bind_mock().await;
        let bodies = Arc::new(std::sync::Mutex::new(Vec::<serde_json::Value>::new()));
        let bodies_srv = Arc::clone(&bodies);
        let srv = tokio::spawn(async move {
            for turn_idx in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (_path, raw_body) = read_http_request(&mut sock).await;
                let parsed: serde_json::Value = serde_json::from_str(&raw_body).unwrap_or_default();
                bodies_srv.lock().unwrap().push(parsed);
                let sse = match turn_idx {
                    0 => "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-sw-1\"}}\n\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"Turn 1 ok\"}\n\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-sw-1\",\"model\":\"gpt-5-codex\"}}\n\n",
                    1 => "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-sw-2\"}}\n\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"Turn 2 ok\"}\n\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-sw-2\",\"model\":\"gpt-5-codex\"}}\n\n",
                    // Turn 3 omits response id to verify adapter preserves resumed conversation_id.
                    _ => "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Turn 3 ok\"}\n\ndata: {\"type\":\"response.completed\",\"response\":{\"model\":\"gpt-5-codex\"}}\n\n",
                };
                let http = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sse.len(),
                    sse
                );
                sock.write_all(http.as_bytes()).await.unwrap();
            }
        });

        let api = CodexApiAdapter::new()
            .with_endpoint(format!("http://{addr}/v1/responses"))
            .with_default_model("gpt-5-codex");

        let mut c1 = sample_ctx(wt1.clone(), sample_task("t-api-1", vec!["src/**"], IsolationMode::GitWorktree));
        c1.prompt = "API task 1".to_string();
        c1.cache_key = Some("lokiro:ws:single-win".to_string());
        let (tx1, _rx1) = mpsc::channel(16);
        let o1 = api.execute(c1, tx1).await.unwrap();
        let id1 = o1.raw_output.as_ref().unwrap()["conversation_id"].as_str().unwrap().to_string();
        assert_eq!(id1, "resp-sw-1");

        let mut c2 = sample_ctx(wt2.clone(), sample_task("t-api-2", vec!["src/**"], IsolationMode::GitWorktree));
        c2.prompt = "API task 2".to_string();
        c2.cache_key = Some("lokiro:ws:single-win".to_string());
        c2.session_continuation = Some(SessionContinuation::Resume { session_id: id1.clone() });
        c2.metadata = json!({ "previous_working_dir": wt1.to_string_lossy() });
        let (tx2, _rx2) = mpsc::channel(16);
        let o2 = api.execute(c2, tx2).await.unwrap();
        let raw2 = o2.raw_output.as_ref().unwrap();
        assert_eq!(raw2["conversation_id"], "resp-sw-2");
        assert_eq!(raw2["previous_response_id"], "resp-sw-1");

        let mut c3 = sample_ctx(wt2.clone(), sample_task("t-api-3", vec!["src/**"], IsolationMode::GitWorktree));
        c3.prompt = "API task 3".to_string();
        c3.cache_key = Some("lokiro:ws:single-win".to_string());
        c3.session_continuation = Some(SessionContinuation::Resume { session_id: "resp-sw-2".to_string() });
        let (tx3, _rx3) = mpsc::channel(16);
        let o3 = api.execute(c3, tx3).await.unwrap();
        assert_eq!(o3.raw_output.as_ref().unwrap()["conversation_id"], "resp-sw-2");

        srv.await.unwrap();
        let captured = bodies.lock().unwrap();
        assert_eq!(captured.len(), 3);
        assert!(captured[0].get("previous_response_id").is_none());
        assert_eq!(captured[1]["previous_response_id"], "resp-sw-1");
        assert!(
            captured[1]["input"].as_str().unwrap().contains("[Working Directory Switched:"),
            "input={}",
            captured[1]["input"]
        );
        assert_eq!(captured[2]["previous_response_id"], "resp-sw-2");
    }

    // 3. GeminiApiAdapter: multi-task Resume preserves identical conversation_id, history, and working_dir switch.
    {
        let (listener, addr) = bind_mock().await;
        let bodies = Arc::new(std::sync::Mutex::new(Vec::<serde_json::Value>::new()));
        let bodies_srv = Arc::clone(&bodies);
        let srv = tokio::spawn(async move {
            for turn_idx in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (_path, raw_body) = read_http_request(&mut sock).await;
                let parsed: serde_json::Value = serde_json::from_str(&raw_body).unwrap_or_default();
                bodies_srv.lock().unwrap().push(parsed);
                let text = if turn_idx == 0 { "Gemini task 1 done" } else { "Gemini task 2 done" };
                write_http_json(
                    &mut sock,
                    "200 OK",
                    &json!({ "candidates": [{ "content": { "parts": [{ "text": text }] } }] }),
                )
                .await;
            }
        });

        let gem = GeminiApiAdapter::new()
            .with_base_url(format!("http://{addr}/v1beta"))
            .with_default_model("gemini-2.5-flash");

        let mut g1 = sample_ctx(wt1.clone(), sample_task("t-gem-1", vec!["src/**"], IsolationMode::GitWorktree));
        g1.cache_key = Some("gem-single-win-session".to_string());
        g1.prompt = "Gemini task 1".to_string();
        let (tx1, _rx1) = mpsc::channel(16);
        let go1 = gem.execute(g1, tx1).await.unwrap();
        let gconv1 = go1.raw_output.as_ref().unwrap()["conversation_id"].as_str().unwrap().to_string();
        assert_eq!(gconv1, "gem-single-win-session");

        let mut g2 = sample_ctx(wt2.clone(), sample_task("t-gem-2", vec!["src/**"], IsolationMode::GitWorktree));
        g2.session_continuation = Some(SessionContinuation::Resume { session_id: gconv1.clone() });
        g2.conversation_history = vec![
            ConversationTurn { role: "user".to_string(), text: "Gemini task 1".to_string() },
            ConversationTurn { role: "ASSISTANT".to_string(), text: go1.summary.clone() },
        ];
        g2.prompt = "Gemini task 2".to_string();
        g2.metadata = json!({ "previous_working_dir": wt1.to_string_lossy() });
        let (tx2, _rx2) = mpsc::channel(16);
        let go2 = gem.execute(g2, tx2).await.unwrap();
        let gconv2 = go2.raw_output.as_ref().unwrap()["conversation_id"].as_str().unwrap().to_string();
        assert_eq!(gconv2, gconv1, "GeminiApiAdapter must preserve exact conversation_id across tasks");

        srv.await.unwrap();
        let captured = bodies.lock().unwrap();
        assert_eq!(captured.len(), 2);
        let contents_t2 = captured[1]["contents"].as_array().unwrap();
        assert_eq!(contents_t2.len(), 3);
        assert_eq!(contents_t2[1]["role"], "model");
        assert_eq!(contents_t2[1]["parts"][0]["text"], "Gemini task 1 done");
        let t2_text = contents_t2[2]["parts"][0]["text"].as_str().unwrap();
        assert!(t2_text.contains("[Working Directory Switched:"), "t2_text={t2_text}");
        assert!(t2_text.contains("Gemini task 2"), "t2_text={t2_text}");
    }
}
