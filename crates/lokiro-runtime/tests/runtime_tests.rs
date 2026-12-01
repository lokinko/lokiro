use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use chrono::{Duration as ChronoDuration, Utc};
use serde_json::json;
use tokio::process::Command;
use tokio::sync::mpsc;
use uuid::Uuid;

use lokiro_core::{
    AgentProvider, AgentTransport, ApprovalKind, ApprovalPolicy, DiscoveryPolicy, FileLease,
    IsolationMode, LokiroError, LokiroResult, ReasoningEffort, TaskNode, TaskStatus,
};
use lokiro_runtime::{
    ANTIGRAVITY_MODEL_PRESETS, ANTIGRAVITY_SUPPORTED_EFFORTS, AdapterEvent, AntigravityCliAdapter,
    AntigravityConnector, AntigravityConversationAdapter, AntigravityModelTier, ApprovalBridge,
    ApprovalDecision, BoxFuture, CliProjectEnvAction, CodexApiAdapter, CodexAppServerAdapter,
    CodexExecAdapter, ConversationTurn, DEFAULT_ANTIGRAVITY_EFFORT, DEFAULT_ANTIGRAVITY_MODEL,
    ExecutionContext, GeminiApiAdapter, JsonRpcFrame, LeaseAcquireRequest, LeaseEvaluator,
    LeaseManager, MAX_CODEX_API_CONCURRENCY, MAX_PROMPT_CACHE_KEY_LEN, MockAgentAdapter,
    MockAgentConfig, MockFileWrite, MockRuntimeCallbacks, RuntimeAdapter, SessionContinuation,
    WorktreeManager, antigravity_default_effort_for_model, antigravity_preset_model_ids,
    antigravity_project_path_matches, antigravity_tier_for_effort,
    compact_gemini_conversation_history, detect_local_runtimes, find_antigravity_model_preset,
    format_codex_approval_response, normalize_antigravity_project_path, normalize_prompt_cache_key,
    parse_codex_approval_request, parse_codex_notification, parse_jsonrpc_frame,
    resolve_git_binary,
};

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

fn sample_task(id: &str, write_scope: Vec<&str>, isolation_mode: IsolationMode) -> TaskNode {
    let now = Utc::now();
    TaskNode {
        id: id.to_string(),
        workspace_id: "ws-1".to_string(),
        title: format!("Task {id}"),
        description: "Implement runtime unit".to_string(),
        status: TaskStatus::Ready,
        priority: 10,
        isolation_mode,
        approval_policy: ApprovalPolicy::None,
        discovery_policy: DiscoveryPolicy::default(),
        write_scope: write_scope.into_iter().map(str::to_string).collect(),
        read_scope: vec![],
        context_doc_ids: vec![],
        assigned_agent_id: None,
        preferred_provider: None,
        created_by_type: lokiro_core::TaskAuthorType::Human,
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

fn sample_ctx(working_dir: PathBuf, task: TaskNode) -> ExecutionContext {
    ExecutionContext {
        workspace_id: task.workspace_id.clone(),
        run_id: Some("run-12345678".to_string()),
        step_id: "step-1".to_string(),
        agent_id: "agent-1".to_string(),
        task,
        workspace_root: working_dir.clone(),
        working_dir,
        mcp_server_url: Some("http://127.0.0.1:8787/mcp".to_string()),
        prompt: "Build and verify module".to_string(),
        system_prompt: None,
        session_continuation: None,
        cache_key: None,
        conversation_history: Vec::new(),
        model: Some("gpt-4.1".to_string()),
        effort: Some(lokiro_core::ReasoningEffort::High),
        approval_handler: None,
        metadata: json!({}),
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
    assert!(matches!(
        LeaseEvaluator::normalize_glob("../etc/passwd"),
        Err(LokiroError::PolicyViolation(_))
    ));
    assert!(matches!(
        LeaseEvaluator::normalize_glob("/etc/passwd"),
        Err(LokiroError::PolicyViolation(_))
    ));
    assert!(matches!(
        LeaseEvaluator::normalize_glob(r"C:\Windows\System32"),
        Err(LokiroError::PolicyViolation(_))
    ));
}

#[test]
fn lease_manager_conflicts_and_ttl_expiration() {
    let mgr = LeaseManager::new();
    let t0 = Utc::now();

    let l1 = mgr
        .acquire(
            LeaseAcquireRequest {
                workspace_id: "ws-1".into(),
                run_id: Some("run-1".into()),
                task_id: "task-1".into(),
                agent_id: "agent-1".into(),
                glob_pattern: "crates/lokiro-core/**".into(),
                exclusive: true,
                ttl_seconds: Some(30),
            },
            t0,
        )
        .expect("initial lease should succeed");

    // Conflicting exclusive lease from another task is denied
    let conflict = mgr.acquire(
        LeaseAcquireRequest {
            workspace_id: "ws-1".into(),
            run_id: Some("run-1".into()),
            task_id: "task-2".into(),
            agent_id: "agent-2".into(),
            glob_pattern: "crates/lokiro-core/src/compiler.rs".into(),
            exclusive: true,
            ttl_seconds: Some(30),
        },
        t0 + ChronoDuration::seconds(5),
    );
    assert!(matches!(conflict, Err(LokiroError::LeaseDenied(_))));

    // Idempotent renewal by same (task_id, agent_id, glob)
    let renewed = mgr
        .acquire(
            LeaseAcquireRequest {
                workspace_id: "ws-1".into(),
                run_id: Some("run-1".into()),
                task_id: "task-1".into(),
                agent_id: "agent-1".into(),
                glob_pattern: "./crates\\lokiro-core/**".into(),
                exclusive: true,
                ttl_seconds: Some(60),
            },
            t0 + ChronoDuration::seconds(10),
        )
        .expect("renewal should succeed");
    assert_eq!(renewed.id, l1.id);
    assert_eq!(renewed.expires_at, t0 + ChronoDuration::seconds(70));

    // After TTL expiration, sweep frees it and task-2 can acquire
    let after_ttl = t0 + ChronoDuration::seconds(71);
    let swept = mgr.sweep_expired(after_ttl).expect("sweep");
    assert_eq!(swept.len(), 1);
    assert_eq!(swept[0].id, l1.id);

    let l2 = mgr
        .acquire(
            LeaseAcquireRequest {
                workspace_id: "ws-1".into(),
                run_id: Some("run-1".into()),
                task_id: "task-2".into(),
                agent_id: "agent-2".into(),
                glob_pattern: "crates/lokiro-core/src/compiler.rs".into(),
                exclusive: true,
                ttl_seconds: Some(30),
            },
            after_ttl,
        )
        .expect("task-2 acquires after expiration");
    assert_eq!(l2.task_id, "task-2");

    // Shared read leases coexist on overlapping patterns
    let read_a = FileLease {
        id: "r-a".into(),
        workspace_id: "ws-1".into(),
        run_id: None,
        task_id: "t-a".into(),
        agent_id: "ag-a".into(),
        glob_pattern: "src/**".into(),
        exclusive: false,
        acquired_at: after_ttl,
        expires_at: after_ttl + ChronoDuration::seconds(60),
    };
    let shared_leases = [read_a];
    let read_conflicts = LeaseEvaluator::find_conflicts(
        "ws-1",
        "t-b",
        "ag-b",
        "src/api/*",
        false,
        &shared_leases,
        after_ttl,
    )
    .unwrap();
    assert!(read_conflicts.is_empty());
}

#[test]
fn lease_manager_track_release_and_race_free_reconcile() {
    let mgr = LeaseManager::new();
    let t0 = Utc::now();

    let l1 = FileLease {
        id: "sqlite-lease-1".into(),
        workspace_id: "ws-sync".into(),
        run_id: Some("run-1".into()),
        task_id: "task-1".into(),
        agent_id: "ag-1".into(),
        glob_pattern: "src/a.rs".into(),
        exclusive: true,
        acquired_at: t0,
        expires_at: t0 + ChronoDuration::seconds(120),
    };
    let l2 = FileLease {
        id: "sqlite-lease-2".into(),
        workspace_id: "ws-sync".into(),
        run_id: Some("run-1".into()),
        task_id: "task-2".into(),
        agent_id: "ag-2".into(),
        glob_pattern: "src/b.rs".into(),
        exclusive: true,
        acquired_at: t0,
        expires_at: t0 + ChronoDuration::seconds(120),
    };
    mgr.track(l1.clone()).unwrap();
    mgr.track(l2.clone()).unwrap();

    // Capture snapshot_seq BEFORE a concurrent acquisition of l3.
    let snap_seq = mgr.current_seq();

    // Concurrent acquisition happens after snapshot_seq while l1 was deleted in SQLite.
    let l3 = FileLease {
        id: "sqlite-lease-3".into(),
        workspace_id: "ws-sync".into(),
        run_id: None,
        task_id: "task-3".into(),
        agent_id: "ag-3".into(),
        glob_pattern: "src/c.rs".into(),
        exclusive: true,
        acquired_at: t0,
        expires_at: t0 + ChronoDuration::seconds(120),
    };
    mgr.track(l3.clone()).unwrap();

    // Reconcile with SQLite snapshot containing only l2 (l1 was released; l3 wasn't in snapshot yet).
    mgr.reconcile_workspace("ws-sync", vec![l2.clone()], snap_seq)
        .unwrap();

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
    mgr.reconcile_workspace("ws-sync", vec![l1.clone(), l2.clone()], stale_snap_seq)
        .unwrap();
    assert!(
        mgr.active_leases("ws-sync", t0).unwrap().is_empty(),
        "stale reconcile snapshot must not resurrect concurrently released leases"
    );

    // Re-tracking a lease explicitly after release works normally.
    mgr.track(l1.clone()).unwrap();
    assert_eq!(mgr.active_leases("ws-sync", t0).unwrap().len(), 1);
}

async fn run_git_cmd(cwd: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new(resolve_git_binary())
        .args(args)
        .current_dir(cwd)
        .output()
        .await
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed: {} {}",
        args,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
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
    let info = mgr
        .create_worktree(repo, "run-abcdef1234", "task-98765432", Some("main"))
        .await
        .expect("create worktree");

    assert_eq!(info.branch, "lokiro/run-abcd/task-987");
    assert!(info.worktree_path.exists());

    // Edit existing tracked file AND add new untracked file in isolated worktree
    std::fs::write(info.worktree_path.join("README.md"), "# Initial\nUpdated in worktree\n")
        .expect("edit readme");
    std::fs::write(info.worktree_path.join("feature.txt"), "hello lokiro\n")
        .expect("add feature.txt");

    let diff = mgr
        .capture_diff_summary(&info.worktree_path)
        .await
        .expect("capture diff summary");
    assert!(
        diff.changed_files.contains(&"README.md".to_string()),
        "diff was: {diff:?}"
    );
    assert!(
        diff.changed_files.contains(&"feature.txt".to_string()),
        "diff was: {diff:?}"
    );
    assert!(diff.stat.contains("README.md"));
    assert!(diff.patch.contains("Updated in worktree"));
    assert!(diff.patch.contains("hello lokiro"));
    assert!(!diff.truncated);

    // Commit in worktree, merge back to main, and cleanup
    let raw_status = run_git_cmd(&info.worktree_path, &["status", "--porcelain", "-uall"]).await;
    let commit_sha = mgr
        .commit_worktree_changes(&info.worktree_path, "feat: add feature in worktree")
        .await
        .expect("commit worktree changes");
    assert!(
        commit_sha.is_some(),
        "commit_sha was None; worktree={} raw_status={raw_status:?} diff={diff:?}",
        info.worktree_path.display()
    );

    let merge_sha = mgr
        .merge_worktree_to_base(repo, &info.branch, "main")
        .await
        .expect("merge worktree to main");
    assert!(!merge_sha.is_empty());
    assert_eq!(
        std::fs::read_to_string(repo.join("feature.txt")).unwrap(),
        "hello lokiro\n"
    );

    mgr.cleanup_worktree(repo, &info.worktree_path, Some(&info.branch))
        .await
        .expect("cleanup worktree");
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
    let wt = mgr
        .create_worktree(repo, "run-conf1234", "task-conf1234", Some("main"))
        .await
        .expect("create worktree");

    std::fs::write(
        wt.worktree_path.join("shared.txt"),
        "branch edit line that is long enough to trigger bounded truncation\n",
    )
    .unwrap();

    let diff = mgr
        .capture_diff_summary(&wt.worktree_path)
        .await
        .expect("bounded diff");
    assert!(diff.truncated);
    assert!(diff.patch.len() <= 64);
    assert!(diff.patch.ends_with("... [truncated]"));

    mgr.commit_worktree_changes(&wt.worktree_path, "wt edit")
        .await
        .expect("commit wt");

    // Conflicting edit on main
    std::fs::write(repo.join("shared.txt"), "main conflicting edit\n").unwrap();
    run_git_cmd(repo, &["add", "shared.txt"]).await;
    run_git_cmd(repo, &["commit", "-m", "main edit"]).await;

    let merge_res = mgr.merge_worktree_to_base(repo, &wt.branch, "main").await;
    assert!(matches!(merge_res, Err(LokiroError::Conflict(_))));

    mgr.cleanup_run_worktrees(repo, "run-conf1234")
        .await
        .expect("cleanup run worktrees");
    assert!(!wt.worktree_path.exists());
}

#[tokio::test]
async fn codex_jsonrpc_approval_parsing_serialization_and_bridge() {
    let raw_req = r#"{"jsonrpc":"2.0","id":99,"method":"item/commandExecution/requestApproval","params":{"command":"cargo test -p lokiro-runtime","cwd":"/repo","reason":"Run unit tests"}}"#;

    let frame = parse_jsonrpc_frame(raw_req).expect("parse server request");
    let (id, method, params) = match frame {
        JsonRpcFrame::ServerRequest { id, method, params } => (id, method, params),
        other => panic!("expected ServerRequest, got {other:?}"),
    };

    let approval = parse_codex_approval_request(&id, &method, &params)
        .expect("should parse command approval");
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
    assert_eq!(
        accept_json,
        json!({
            "jsonrpc": "2.0",
            "id": 99,
            "result": { "decision": "accept" }
        })
    );

    let decline_json = format_codex_approval_response(id, ApprovalDecision::Decline);
    assert_eq!(decline_json["result"]["decision"], "decline");

    // Notification parser
    let delta_evt = parse_codex_notification(
        "step-1",
        "item/agentMessage/delta",
        &json!({ "delta": "hello " }),
    )
    .unwrap();
    assert!(matches!(
        delta_evt,
        AdapterEvent::OutputDelta { ref text, .. } if text == "hello "
    ));

    // Codex exec CLI args + JSONL line parsing
    let task = sample_task("t-exec", vec!["crates/lokiro-runtime/**"], IsolationMode::GitWorktree);
    let ctx = sample_ctx(PathBuf::from("/tmp/repo"), task);
    let exec_args = CodexExecAdapter::build_args(&ctx);
    assert!(exec_args.starts_with(&[
        "exec".to_string(),
        "--json".to_string(),
        "--cd".to_string(),
    ]));
    assert!(exec_args.contains(&"workspace-write".to_string()));
    assert!(exec_args.contains(&"model_reasoning_effort=\"high\"".to_string()));
    assert!(exec_args.contains(&"mcp_servers.lokiro.url=\"http://127.0.0.1:8787/mcp\"".to_string()));

    let turn_req = CodexAppServerAdapter::build_turn_start_request_with_effort(
        "thread-1",
        "Run tests",
        Some(lokiro_core::ReasoningEffort::XHigh),
    );
    assert_eq!(turn_req["params"]["effort"], "xhigh");

    let exec_evt = CodexExecAdapter::parse_jsonl_line(
        "step-1",
        r#"{"type":"item.completed","item":{"type":"agent_message","text":"All tests passed"}}"#,
    )
    .unwrap();
    assert!(matches!(
        exec_evt,
        AdapterEvent::OutputDelta { ref text, .. } if text == "All tests passed"
    ));

    // App-server handshake serialization
    let (init, initialized, thread_start) = CodexAppServerAdapter::build_handshake_requests(&ctx);
    assert_eq!(init["method"], "initialize");
    assert_eq!(initialized["method"], "initialized");
    assert_eq!(thread_start["method"], "thread/start");
}

#[tokio::test]
async fn antigravity_mcp_config_generator_and_cli_parser() {
    let temp = TempDirGuard::new("lokiro-agy-test");
    let agents_dir = temp.path.join(".agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::write(
        agents_dir.join("mcp_config.json"),
        r#"{"mcpServers":{"other":{"serverUrl":"http://127.0.0.1:9999/mcp"}}}"#,
    )
    .unwrap();

    let written_path = AntigravityConnector::write_mcp_config(&temp.path, 8787)
        .await
        .expect("write .agents/mcp_config.json");
    assert_eq!(written_path, agents_dir.join("mcp_config.json"));

    let raw = std::fs::read_to_string(&written_path).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        parsed["mcpServers"]["lokiro"]["serverUrl"],
        "http://127.0.0.1:8787/mcp"
    );
    // Existing server entry preserved
    assert_eq!(
        parsed["mcpServers"]["other"]["serverUrl"],
        "http://127.0.0.1:9999/mcp"
    );

    assert_eq!(
        AntigravityConnector::codex_mcp_add_command(8787),
        "codex mcp add lokiro --url http://127.0.0.1:8787/mcp"
    );
    let launch_cmd = AntigravityConnector::codex_launch_command(
        Some("codex/gpt-6.2-sol"),
        Some(lokiro_core::ReasoningEffort::High),
        None,
    );
    assert!(launch_cmd.contains("-m codex/gpt-6.2-sol"));
    assert!(launch_cmd.contains("model_reasoning_effort=\"high\""));

    let bootstrap_prompt = AntigravityConnector::render_agent_bootstrap_prompt(
        "ws-1",
        "codex-reviewer",
        AgentProvider::Codex,
        AgentTransport::McpStreamableHttp,
        Some("codex/gpt-6.2-sol"),
        Some(lokiro_core::ReasoningEffort::High),
        &["reviewer".to_string()],
        "http://127.0.0.1:8787/mcp",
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
    )
    .unwrap();
    assert!(matches!(
        ndjson_evt,
        AdapterEvent::OutputDelta { ref text, .. } if text == "Done!"
    ));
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
    for h in handles {
        h.await.unwrap();
    }
    assert!(peak.load(Ordering::SeqCst) <= 15);
    assert!(peak.load(Ordering::SeqCst) > 1);

    // SSE frame parsing
    let delta = CodexApiAdapter::parse_sse_event(
        "s1",
        Some("response.output_text.delta"),
        r#"{"type":"response.output_text.delta","delta":"chunk"}"#,
    )
    .unwrap();
    assert!(matches!(
        delta,
        AdapterEvent::OutputDelta { ref text, .. } if text == "chunk"
    ));

    let completed = CodexApiAdapter::parse_sse_event(
        "s1",
        None,
        r#"{"type":"response.completed","response":{"output":[{"content":[{"text":"final"}]}]}}"#,
    )
    .unwrap();
    assert!(matches!(
        completed,
        AdapterEvent::Completed { ref summary, .. } if summary == "final"
    ));

    // Gemini API helpers
    let gemini = GeminiApiAdapter::new();
    assert_eq!(
        gemini.build_endpoint_url("gemini-2.5-flash"),
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:generateContent"
    );
    let gem_text = GeminiApiAdapter::extract_response_text(&json!({
        "candidates": [{"content": {"parts": [{"text": "Hello "}, {"text": "Gemini"}]}}]
    }));
    assert_eq!(gem_text, "Hello Gemini");
}

struct RecordingCallbacks {
    events: std::sync::Mutex<Vec<String>>,
}

impl RecordingCallbacks {
    fn new() -> Self {
        Self {
            events: std::sync::Mutex::new(Vec::new()),
        }
    }
}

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

    fn on_peer_discover(
        &self,
        task_id: &str,
        _agent_id: &str,
    ) -> BoxFuture<'_, LokiroResult<Vec<String>>> {
        self.events
            .lock()
            .unwrap()
            .push(format!("discover:{task_id}"));
        Box::pin(async { Ok(vec!["peer-task-2".to_string()]) })
    }

    fn on_discussion_post(
        &self,
        task_id: &str,
        _agent_id: &str,
        message: &str,
    ) -> BoxFuture<'_, LokiroResult<()>> {
        self.events
            .lock()
            .unwrap()
            .push(format!("discuss:{task_id}:{message}"));
        Box::pin(async { Ok(()) })
    }

    fn on_handoff(
        &self,
        task_id: &str,
        _agent_id: &str,
        summary: &str,
    ) -> BoxFuture<'_, LokiroResult<()>> {
        self.events
            .lock()
            .unwrap()
            .push(format!("handoff:{task_id}:{summary}"));
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn mock_agent_adapter_executes_callbacks_writes_file_and_emits_events() {
    let temp = TempDirGuard::new("lokiro-mock-test");
    let callbacks = Arc::new(RecordingCallbacks::new());
    let adapter = MockAgentAdapter::new(MockAgentConfig {
        step_delay: Duration::from_millis(1),
        file_write: Some(MockFileWrite {
            relative_path: "out/result.txt".into(),
            content: "mock output\n".into(),
        }),
        discussion_message: Some("checking interface with peer-task-2".into()),
        handoff_summary: Some("mock handoff done".into()),
        simulate_failure: None,
    })
    .with_callbacks(callbacks.clone());

    assert_eq!(adapter.provider(), AgentProvider::Mock);
    assert_eq!(adapter.transport(), AgentTransport::InProcess);

    let task = sample_task("t-mock", vec!["out/**"], IsolationMode::GitWorktree);
    let ctx = sample_ctx(temp.path.clone(), task);
    let (tx, mut rx) = mpsc::channel(32);

    let outcome = adapter.execute(ctx, tx).await.expect("mock execute");
    assert_eq!(outcome.summary, "mock handoff done");
    assert_eq!(outcome.changed_files, vec!["out/result.txt".to_string()]);
    assert_eq!(
        std::fs::read_to_string(temp.path.join("out/result.txt")).unwrap(),
        "mock output\n"
    );

    let mut seen_started = false;
    let mut seen_artifact = false;
    let mut seen_completed = false;
    while let Ok(evt) = rx.try_recv() {
        match evt {
            AdapterEvent::Started { .. } => seen_started = true,
            AdapterEvent::Artifact { .. } => seen_artifact = true,
            AdapterEvent::Completed { .. } => seen_completed = true,
            _ => {}
        }
    }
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
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let poll_count = Arc::new(AtomicUsize::new(0));
    let poll_count_srv = Arc::clone(&poll_count);

    let server_task = tokio::spawn(async move {
        for _ in 0..3 {
            let (mut sock, _) = listener.accept().await.unwrap();
            let poll_ref = Arc::clone(&poll_count_srv);
            let mut buf = vec![0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]).to_string();
            let lower = req_text.to_ascii_lowercase();
            assert!(lower.contains("connect-protocol-version: 1"), "{req_text}");
            assert!(
                lower.contains("x-antigravity-csrf-token: test-csrf-token"),
                "{req_text}"
            );

            let resp_body = if req_text.contains("CreateConversation") {
                assert!(req_text.contains("proj-123"));
                assert!(req_text.contains("\"model\":\"pro\""));
                json!({
                    "conversation": {
                        "id": "conv-abc",
                        "state": {
                            "runState": "RUN_STATE_RUNNING",
                            "summary": ""
                        }
                    }
                })
            } else {
                let c = poll_ref.fetch_add(1, Ordering::SeqCst) + 1;
                if c == 1 {
                    json!({
                        "conversation": {
                            "id": "conv-abc",
                            "state": {
                                "runState": "RUN_STATE_RUNNING",
                                "summary": "Working..."
                            }
                        }
                    })
                } else {
                    json!({
                        "conversation": {
                            "id": "conv-abc",
                            "state": {
                                "runState": "RUN_STATE_IDLE",
                                "summary": "Implemented Wave 0 task via Antigravity"
                            }
                        }
                    })
                }
            };

            let body_str = serde_json::to_string(&resp_body).unwrap();
            let http_resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body_str.len(),
                body_str
            );
            sock.write_all(http_resp.as_bytes()).await.unwrap();
        }
    });

    let adapter = AntigravityConversationAdapter::with_endpoint(
        format!("http://{addr}"),
        "test-csrf-token",
        Some("proj-123".to_string()),
    )
    .with_poll_interval(Duration::from_millis(15));

    assert_eq!(adapter.provider(), AgentProvider::Antigravity);
    assert_eq!(adapter.transport(), AgentTransport::AntigravityConversation);

    let task = sample_task("t-conv", vec!["crates/**"], IsolationMode::GitWorktree);
    let mut ctx = sample_ctx(PathBuf::from("."), task);
    ctx.model = Some("gemini-4-neon-high".to_string());
    // "gemini-4-neon-high" is preserved; test also maps "flash" aliases cleanly:
    assert_eq!(
        AntigravityConversationAdapter::map_model_for_conversation_service(Some("gemini-2.5-flash")),
        "flash"
    );
    ctx.model = Some("pro".to_string());

    let (tx, mut rx) = mpsc::channel(16);
    let outcome = adapter.execute(ctx, tx).await.expect("execute conversation");
    assert_eq!(outcome.summary, "Implemented Wave 0 task via Antigravity");
    assert_eq!(poll_count.load(Ordering::SeqCst), 2);

    let mut saw_completed = false;
    while let Ok(evt) = rx.try_recv() {
        if matches!(evt, AdapterEvent::Completed { .. }) {
            saw_completed = true;
        }
    }
    assert!(saw_completed);
    server_task.await.unwrap();
}

#[tokio::test]
async fn git_worktree_utf8_chinese_paths_and_dirty_repo_detection() {
    let temp = TempDirGuard::new("lokiro-wt-utf8");
    let repo_root = temp.path.join("repo");
    std::fs::create_dir_all(&repo_root).unwrap();

    let run_git = |args: &[&str]| {
        let out = std::process::Command::new(resolve_git_binary())
            .args(args)
            .current_dir(&repo_root)
            .output()
            .expect("git command");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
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
    let wt = mgr
        .create_worktree(&repo_root, "run-utf8", "task-zh", None)
        .await
        .expect("create worktree");
    let zh_file = wt.worktree_path.join("中文说明.md");
    std::fs::write(&zh_file, "# 中文支持\n测试 UTF-8 文件路径\n").unwrap();

    let diff = mgr
        .capture_diff_summary(&wt.worktree_path)
        .await
        .expect("capture diff summary");
    assert!(
        diff.changed_files.iter().any(|p| p == "中文说明.md"),
        "expected unescaped UTF-8 filename in changed_files, got: {:?}",
        diff.changed_files
    );

    let sha = mgr
        .commit_worktree_changes(&wt.worktree_path, "feat: 加入对中文的支持")
        .await
        .expect("commit worktree")
        .expect("commit sha");
    assert!(!sha.is_empty());

    // Modify the now-tracked Chinese file and verify stat + patch also keep unescaped UTF-8 paths.
    std::fs::write(&zh_file, "# 中文支持\n测试 UTF-8 文件路径\n追踪文件修改\n").unwrap();
    let tracked_diff = mgr
        .capture_diff_summary(&wt.worktree_path)
        .await
        .expect("capture tracked utf8 diff summary");
    assert!(
        tracked_diff.changed_files.iter().any(|p| p == "中文说明.md"),
        "expected unescaped UTF-8 filename in tracked changed_files, got: {:?}",
        tracked_diff.changed_files
    );
    assert!(
        tracked_diff.stat.contains("中文说明.md") && !tracked_diff.stat.contains("\\344"),
        "expected unescaped UTF-8 filename in diff stat, got: {}",
        tracked_diff.stat
    );
    assert!(
        tracked_diff.patch.contains("中文说明.md") && !tracked_diff.patch.contains("\\344"),
        "expected unescaped UTF-8 filename in diff patch, got: {}",
        tracked_diff.patch
    );
    let sha2 = mgr
        .commit_worktree_changes(&wt.worktree_path, "feat: 更新中文说明")
        .await
        .expect("commit tracked utf8 edit")
        .expect("second commit sha");
    assert!(!sha2.is_empty());
    assert!(mgr.has_commits_ahead(&repo_root, &wt.branch, "main").await);

    mgr.merge_worktree_to_base(&repo_root, &wt.branch, "main")
        .await
        .expect("merge worktree");
    assert!(repo_root.join("中文说明.md").is_file());

    mgr.cleanup_worktree(&repo_root, &wt.worktree_path, Some(&wt.branch))
        .await
        .expect("cleanup");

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
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    assert_eq!(
        AntigravityConversationAdapter::map_model_with_effort(None, Some(ReasoningEffort::Minimal)),
        "flash_lite"
    );
    assert_eq!(
        AntigravityConversationAdapter::map_model_with_effort(None, Some(ReasoningEffort::Medium)),
        "flash"
    );
    assert_eq!(
        AntigravityConversationAdapter::map_model_with_effort(None, Some(ReasoningEffort::High)),
        "gemini-pro-orchestrator-neon"
    );
    assert_eq!(
        AntigravityConversationAdapter::map_model_with_effort(None, None),
        "gemini-pro-orchestrator-neon"
    );
    assert_eq!(
        AntigravityConversationAdapter::map_model_with_effort(
            Some("Orchestrator Gemini 4 Neon High"),
            None
        ),
        "gemini-pro-orchestrator-neon"
    );
    assert_eq!(
        AntigravityConversationAdapter::map_model_with_effort(Some("gemini-3.8-flash-high"), None),
        "gemini-3.8-flash-high"
    );
    assert_eq!(
        AntigravityConversationAdapter::map_model_with_effort(Some("flash_lite"), Some(ReasoningEffort::Max)),
        "flash_lite"
    );
    assert_eq!(
        AntigravityConversationAdapter::map_model_with_effort(Some("gemini-2.5-flash"), None),
        "flash"
    );
    assert_eq!(
        AntigravityConversationAdapter::map_model_with_effort(Some("gemini-4-neon-high"), None),
        "gemini-4-neon-high"
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let create_models = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let create_models_srv = Arc::clone(&create_models);

    let server_task = tokio::spawn(async move {
        for req_idx in 0..3 {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]).to_string();
            let body_raw = req_text.split("\r\n\r\n").nth(1).unwrap_or("");
            let body_json: serde_json::Value = serde_json::from_str(body_raw).unwrap_or_default();

            let (status_line, resp_body) = if req_text.contains("CreateConversation") {
                let model = body_json["model"].as_str().unwrap_or("").to_string();
                create_models_srv.lock().unwrap().push(model.clone());
                if req_idx == 0 {
                    assert_eq!(model, "custom-unsupported-model");
                    (
                        "HTTP/1.1 400 Bad Request",
                        json!({ "error": "unsupported model tier" }),
                    )
                } else {
                    assert_eq!(model, "flash");
                    (
                        "HTTP/1.1 200 OK",
                        json!({
                            "conversation": {
                                "id": "conv-fallback",
                                "state": {
                                    "runState": "RUN_STATE_RUNNING",
                                    "updateTime": "2026-11-30T00:00:00Z",
                                    "summary": ""
                                }
                            }
                        }),
                    )
                }
            } else {
                (
                    "HTTP/1.1 200 OK",
                    json!({
                        "conversation": {
                            "id": "conv-fallback",
                            "state": {
                                "runState": "RUN_STATE_IDLE",
                                "updateTime": "2026-11-30T00:00:05Z",
                                "summary": "Completed after fallback to flash"
                            }
                        }
                    }),
                )
            };

            let body_str = serde_json::to_string(&resp_body).unwrap();
            let http_resp = format!(
                "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body_str.len(),
                body_str
            );
            sock.write_all(http_resp.as_bytes()).await.unwrap();
        }
    });

    let adapter = AntigravityConversationAdapter::with_endpoint(
        format!("http://{addr}"),
        "csrf-fallback",
        None,
    )
    .with_poll_interval(Duration::from_millis(15));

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
        {
            saw_fallback_progress = true;
        }
    }
    assert!(saw_fallback_progress, "expected fallback progress notification");
    assert_eq!(
        *create_models.lock().unwrap(),
        vec!["custom-unsupported-model".to_string(), "flash".to_string()]
    );
    server_task.await.unwrap();
}

#[tokio::test]
async fn antigravity_conversation_emits_state_and_waits_past_initial_summary() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server_task = tokio::spawn(async move {
        let mut get_polls = 0u32;
        for _ in 0..4 {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]).to_string();

            let resp_body = if req_text.contains("CreateConversation") {
                json!({
                    "conversation": {
                        "id": "conv-state-test",
                        "state": {
                            "runState": "RUN_STATE_IDLE",
                            "updateTime": "2026-11-30T00:00:00Z",
                            "summary": "Initial prompt echo"
                        }
                    }
                })
            } else {
                get_polls += 1;
                match get_polls {
                    1 => json!({
                        "conversation": {
                            "id": "conv-state-test",
                            "state": {
                                "runState": "RUN_STATE_IDLE",
                                "updateTime": "2026-11-30T00:00:00Z",
                                "summary": "Initial prompt echo"
                            }
                        }
                    }),
                    2 => json!({
                        "conversation": {
                            "id": "conv-state-test",
                            "state": {
                                "runState": "RUN_STATE_RUNNING",
                                "updateTime": "2026-11-30T00:00:02Z",
                                "summary": "Working on step..."
                            }
                        }
                    }),
                    _ => json!({
                        "conversation": {
                            "id": "conv-state-test",
                            "state": {
                                "runState": "RUN_STATE_IDLE",
                                "updateTime": "2026-11-30T00:00:05Z",
                                "summary": "Completed after running"
                            }
                        }
                    }),
                }
            };

            let body_str = serde_json::to_string(&resp_body).unwrap();
            let http_resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body_str.len(),
                body_str
            );
            sock.write_all(http_resp.as_bytes()).await.unwrap();
        }
    });

    let adapter = AntigravityConversationAdapter::with_endpoint(
        format!("http://{addr}"),
        "csrf-state",
        None,
    )
    .with_poll_interval(Duration::from_millis(10));

    let task = sample_task("t-conv-state", vec!["crates/**"], IsolationMode::SharedLock);
    let mut ctx = sample_ctx(PathBuf::from("."), task);
    ctx.model = Some("flash".to_string());

    let (tx, mut rx) = mpsc::channel(32);
    let outcome = adapter.execute(ctx, tx).await.expect("execution succeeds");
    assert_eq!(outcome.summary, "Completed after running");

    let mut conv_states = Vec::new();
    while let Ok(evt) = rx.try_recv() {
        if let AdapterEvent::ConversationState {
            conversation_id,
            run_state,
            summary,
            ..
        } = evt
        {
            assert_eq!(conversation_id, "conv-state-test");
            conv_states.push((run_state, summary));
        }
    }

    assert!(
        conv_states.iter().any(|(s, _)| s == "starting"),
        "expected starting state: {conv_states:?}"
    );
    assert!(
        conv_states.iter().any(|(s, _)| s == "RUN_STATE_RUNNING"),
        "expected RUN_STATE_RUNNING state (must not exit prematurely on initial summary): {conv_states:?}"
    );
    assert_eq!(
        conv_states.last().map(|(s, _)| s.as_str()),
        Some("RUN_STATE_IDLE"),
        "expected final RUN_STATE_IDLE state: {conv_states:?}"
    );
    server_task.await.unwrap();
}

#[test]
fn antigravity_model_preset_catalog_and_effort_mapping() {
    assert_eq!(DEFAULT_ANTIGRAVITY_MODEL, "gemini-pro-orchestrator-neon");
    assert_eq!(DEFAULT_ANTIGRAVITY_EFFORT, ReasoningEffort::High);
    assert!(ANTIGRAVITY_SUPPORTED_EFFORTS.contains(&ReasoningEffort::Minimal));
    assert_eq!(
        ANTIGRAVITY_SUPPORTED_EFFORTS,
        &[
            ReasoningEffort::Minimal,
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
            ReasoningEffort::XHigh,
            ReasoningEffort::Max,
        ]
    );

    let ids = antigravity_preset_model_ids();
    assert_eq!(ids.first().copied(), Some("gemini-pro-orchestrator-neon"));
    for expected in [
        "gemini-pro-orchestrator-neon",
        "gemini-4-neon-high",
        "gemini-4-hydrogen-high",
        "gemini-3.8-flash-high",
        "claude-opus-5-5-high",
        "claude-sonnet-5-5-high",
        "pro",
        "flash",
        "flash_lite",
    ] {
        assert!(ids.contains(&expected), "missing preset {expected} in {ids:?}");
    }
    assert_eq!(ids.len(), ANTIGRAVITY_MODEL_PRESETS.len());

    // Effort -> tier mapping (including Minimal)
    assert_eq!(
        antigravity_tier_for_effort(Some(ReasoningEffort::Minimal)),
        AntigravityModelTier::FlashLite
    );
    assert_eq!(
        antigravity_tier_for_effort(Some(ReasoningEffort::Low)),
        AntigravityModelTier::Flash
    );
    assert_eq!(
        antigravity_tier_for_effort(Some(ReasoningEffort::Medium)),
        AntigravityModelTier::Flash
    );
    assert_eq!(
        antigravity_tier_for_effort(Some(ReasoningEffort::High)),
        AntigravityModelTier::Pro
    );
    assert_eq!(
        antigravity_tier_for_effort(Some(ReasoningEffort::XHigh)),
        AntigravityModelTier::Pro
    );
    assert_eq!(
        antigravity_tier_for_effort(Some(ReasoningEffort::Max)),
        AntigravityModelTier::Pro
    );
    assert_eq!(antigravity_tier_for_effort(None), AntigravityModelTier::Pro);

    // Preset lookup + default efforts
    assert_eq!(
        antigravity_default_effort_for_model(Some("flash_lite")),
        ReasoningEffort::Minimal
    );
    assert_eq!(
        antigravity_default_effort_for_model(Some("gemini-2.5-flash")),
        ReasoningEffort::Medium
    );
    assert_eq!(
        antigravity_default_effort_for_model(Some("gemini-4-neon-high")),
        ReasoningEffort::High
    );
    assert!(find_antigravity_model_preset("flash-lite").is_some());
    assert!(find_antigravity_model_preset("antigravity/pro").is_some());

    // Gemini 2.5 aliases and tier aliases map symmetrically
    assert_eq!(
        AntigravityConversationAdapter::map_model_with_effort(Some("gemini-2.5-pro"), Some(ReasoningEffort::Low)),
        "pro"
    );
    assert_eq!(
        AntigravityConversationAdapter::map_model_with_effort(Some("models/gemini-2.5-pro"), None),
        "pro"
    );
    assert_eq!(
        AntigravityConversationAdapter::map_model_with_effort(Some("gemini-2.5-flash"), Some(ReasoningEffort::High)),
        "flash"
    );
    assert_eq!(
        AntigravityConversationAdapter::map_model_with_effort(Some("gemini-2.5-flash-lite"), Some(ReasoningEffort::Max)),
        "flash_lite"
    );
    assert_eq!(
        AntigravityConversationAdapter::map_model_with_effort(Some("flashlite"), None),
        "flash_lite"
    );
    assert_eq!(
        AntigravityConversationAdapter::map_model_with_effort(Some("  "), Some(ReasoningEffort::Minimal)),
        "flash_lite"
    );

    // Concrete Antigravity models stay concrete on initial request while aligning fallback tier
    let neon = AntigravityConversationAdapter::resolve_model_with_effort(
        Some("gemini-4-neon-high"),
        Some(ReasoningEffort::Minimal),
    );
    assert_eq!(neon.request_model, "gemini-4-neon-high");
    assert_eq!(neon.fallback_tier, AntigravityModelTier::Pro);

    let hydrogen = AntigravityConversationAdapter::resolve_model_with_effort(
        Some("gemini-4-hydrogen-high"),
        Some(ReasoningEffort::Low),
    );
    assert_eq!(hydrogen.request_model, "gemini-4-hydrogen-high");
    assert_eq!(hydrogen.fallback_tier, AntigravityModelTier::Pro);

    let claude = AntigravityConversationAdapter::resolve_model_with_effort(
        Some("claude-sonnet-4"),
        Some(ReasoningEffort::Minimal),
    );
    assert_eq!(claude.request_model, "claude-sonnet-4");
    assert_eq!(claude.fallback_tier, AntigravityModelTier::Pro);

    // Ensure substring "pro" inside "project" does not falsely classify as Pro tier
    let opaque_project = AntigravityConversationAdapter::resolve_model_with_effort(
        Some("my-project-model"),
        Some(ReasoningEffort::Low),
    );
    assert_eq!(opaque_project.request_model, "my-project-model");
    assert_eq!(opaque_project.fallback_tier, AntigravityModelTier::Flash);

    // Response model extraction across Connect payload shapes
    assert_eq!(
        AntigravityConversationAdapter::extract_conversation_model(&json!({
            "conversation": {
                "id": "c1",
                "model": "gemini-4-neon-high",
                "state": { "runState": "RUN_STATE_RUNNING" }
            }
        }))
        .as_deref(),
        Some("gemini-4-neon-high")
    );
    assert_eq!(
        AntigravityConversationAdapter::extract_conversation_model(&json!({
            "conversation": {
                "id": "c2",
                "state": {
                    "resolvedModel": "claude-sonnet-4",
                    "model": "pro"
                }
            }
        }))
        .as_deref(),
        Some("claude-sonnet-4")
    );
    assert_eq!(
        AntigravityConversationAdapter::extract_conversation_model(&json!({
            "conversation": {
                "id": "c3",
                "modelConfig": { "modelId": "gemini-4-hydrogen-high" }
            }
        }))
        .as_deref(),
        Some("gemini-4-hydrogen-high")
    );
    assert_eq!(
        AntigravityConversationAdapter::extract_conversation_model(&json!({
            "conversation": {
                "id": "c4",
                "state": { "runState": "RUN_STATE_IDLE", "summary": "ok" }
            }
        })),
        None
    );
}

#[tokio::test]
async fn antigravity_conversation_fallback_aligns_concrete_model_tier() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let create_models = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let create_models_srv = Arc::clone(&create_models);

    let server_task = tokio::spawn(async move {
        for req_idx in 0..3 {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]).to_string();
            let body_raw = req_text.split("\r\n\r\n").nth(1).unwrap_or("");
            let body_json: serde_json::Value = serde_json::from_str(body_raw).unwrap_or_default();

            let (status_line, resp_body) = if req_text.contains("CreateConversation") {
                let model = body_json["model"].as_str().unwrap_or("").to_string();
                create_models_srv.lock().unwrap().push(model.clone());
                if req_idx == 0 {
                    assert_eq!(model, "gemini-4-neon-high");
                    (
                        "HTTP/1.1 400 Bad Request",
                        json!({ "error": "concrete model id unsupported" }),
                    )
                } else {
                    assert_eq!(model, "pro");
                    (
                        "HTTP/1.1 200 OK",
                        json!({
                            "conversation": {
                                "id": "conv-aligned-fallback",
                                "model": "pro",
                                "state": {
                                    "runState": "RUN_STATE_RUNNING",
                                    "updateTime": "2026-11-30T00:00:00Z",
                                    "summary": ""
                                }
                            }
                        }),
                    )
                }
            } else {
                (
                    "HTTP/1.1 200 OK",
                    json!({
                        "conversation": {
                            "id": "conv-aligned-fallback",
                            "state": {
                                "runState": "RUN_STATE_IDLE",
                                "resolvedModel": "gemini-4-hydrogen-high",
                                "updateTime": "2026-11-30T00:00:05Z",
                                "summary": "Completed via aligned pro fallback"
                            }
                        }
                    }),
                )
            };

            let body_str = serde_json::to_string(&resp_body).unwrap();
            let http_resp = format!(
                "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body_str.len(),
                body_str
            );
            sock.write_all(http_resp.as_bytes()).await.unwrap();
        }
    });

    let adapter = AntigravityConversationAdapter::with_endpoint(
        format!("http://{addr}"),
        "csrf-aligned",
        None,
    )
    .with_poll_interval(Duration::from_millis(10));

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

    assert_eq!(
        *create_models.lock().unwrap(),
        vec!["gemini-4-neon-high".to_string(), "pro".to_string()]
    );

    let mut progress_msgs = Vec::new();
    let mut state_models = Vec::new();
    while let Ok(evt) = rx.try_recv() {
        match evt {
            AdapterEvent::Progress { message, .. } => progress_msgs.push(message),
            AdapterEvent::ConversationState {
                model, run_state, ..
            } => state_models.push((run_state, model)),
            _ => {}
        }
    }
    assert!(
        progress_msgs
            .iter()
            .any(|m| m.contains("fallback from gemini-4-neon-high")),
        "expected fallback progress message: {progress_msgs:?}"
    );
    assert!(
        progress_msgs
            .iter()
            .any(|m| m.contains("gemini-4-hydrogen-high")),
        "expected resolved model in progress messages: {progress_msgs:?}"
    );
    assert_eq!(
        state_models.last(),
        Some(&(
            "RUN_STATE_IDLE".to_string(),
            Some("gemini-4-hydrogen-high".to_string())
        ))
    );

    server_task.await.unwrap();
}

#[tokio::test]
async fn antigravity_conversation_extracts_resolved_model_across_create_and_get() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server_task = tokio::spawn(async move {
        let mut polls = 0u32;
        for _ in 0..4 {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]).to_string();
            let body_raw = req_text.split("\r\n\r\n").nth(1).unwrap_or("");
            let body_json: serde_json::Value = serde_json::from_str(body_raw).unwrap_or_default();

            let resp_body = if req_text.contains("CreateConversation") {
                assert_eq!(body_json["model"], "pro");
                json!({
                    "conversation": {
                        "id": "conv-model-track",
                        "model": "gemini-4-neon-high",
                        "state": {
                            "runState": "RUN_STATE_RUNNING",
                            "updateTime": "2026-11-30T00:00:00Z",
                            "summary": ""
                        }
                    }
                })
            } else {
                polls += 1;
                match polls {
                    1 => json!({
                        "conversation": {
                            "id": "conv-model-track",
                            "state": {
                                "runState": "RUN_STATE_RUNNING",
                                "updateTime": "2026-11-30T00:00:01Z",
                                "summary": "Executing step"
                            }
                        }
                    }),
                    2 => json!({
                        "conversation": {
                            "id": "conv-model-track",
                            "state": {
                                "runState": "RUN_STATE_RUNNING",
                                "resolvedModel": "claude-sonnet-4",
                                "updateTime": "2026-11-30T00:00:02Z",
                                "summary": "Executing step"
                            }
                        }
                    }),
                    _ => json!({
                        "conversation": {
                            "id": "conv-model-track",
                            "state": {
                                "runState": "RUN_STATE_IDLE",
                                "updateTime": "2026-11-30T00:00:05Z",
                                "summary": "Finished with claude-sonnet-4"
                            }
                        }
                    }),
                }
            };

            let body_str = serde_json::to_string(&resp_body).unwrap();
            let http_resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body_str.len(),
                body_str
            );
            sock.write_all(http_resp.as_bytes()).await.unwrap();
        }
    });

    let adapter = AntigravityConversationAdapter::with_endpoint(
        format!("http://{addr}"),
        "csrf-track",
        None,
    )
    .with_poll_interval(Duration::from_millis(10));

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
            AdapterEvent::ConversationState {
                run_state, model, ..
            } => conv_states.push((run_state, model)),
            AdapterEvent::Progress { message, .. } => progress_msgs.push(message),
            AdapterEvent::Completed { raw_output, .. } => completed_raw = raw_output,
            _ => {}
        }
    }

    // CreateConversation resolved to gemini-4-neon-high, then GetConversation updated to claude-sonnet-4,
    // and poll 3 (which omitted model) preserved claude-sonnet-4 without reverting to "pro".
    assert!(
        conv_states
            .iter()
            .any(|(st, m)| st == "RUN_STATE_RUNNING" && m.as_deref() == Some("gemini-4-neon-high")),
        "expected initial resolved model in ConversationState: {conv_states:?}"
    );
    assert!(
        conv_states
            .iter()
            .any(|(st, m)| st == "RUN_STATE_RUNNING" && m.as_deref() == Some("claude-sonnet-4")),
        "expected updated resolved model in ConversationState: {conv_states:?}"
    );
    assert_eq!(
        conv_states.last(),
        Some(&("RUN_STATE_IDLE".to_string(), Some("claude-sonnet-4".to_string())))
    );
    assert!(
        progress_msgs
            .iter()
            .any(|m| m.contains("gemini-4-neon-high"))
            && progress_msgs.iter().any(|m| m.contains("claude-sonnet-4")),
        "expected resolved models in Progress events: {progress_msgs:?}"
    );
    assert_eq!(completed_raw, Some(raw));

    server_task.await.unwrap();
}

#[tokio::test]
async fn antigravity_conversation_late_resolved_model_on_idle_and_no_upgrade_fallback() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    // 1. Late model discovery arriving only on final RUN_STATE_IDLE GetConversation response
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server_task = tokio::spawn(async move {
        for _ in 0..2 {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]).to_string();
            let body_raw = req_text.split("\r\n\r\n").nth(1).unwrap_or("");
            let body_json: serde_json::Value = serde_json::from_str(body_raw).unwrap_or_default();

            let resp_body = if req_text.contains("CreateConversation") {
                assert_eq!(body_json["model"], "flash_lite");
                json!({
                    "conversation": {
                        "id": "conv-late-idle",
                        "state": {
                            "runState": "RUN_STATE_IDLE",
                            "updateTime": "2026-11-30T00:00:00Z",
                            "summary": "Queued"
                        }
                    }
                })
            } else {
                json!({
                    "conversation": {
                        "id": "conv-late-idle",
                        "state": {
                            "runState": "RUN_STATE_IDLE",
                            "effectiveModel": "gemini-2.5-flash-lite",
                            "updateTime": "2026-11-30T00:00:02Z",
                            "summary": "Done on flash_lite"
                        }
                    }
                })
            };

            let body_str = serde_json::to_string(&resp_body).unwrap();
            let http_resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body_str.len(),
                body_str
            );
            sock.write_all(http_resp.as_bytes()).await.unwrap();
        }
    });

    let adapter = AntigravityConversationAdapter::with_endpoint(
        format!("http://{addr}"),
        "csrf-late",
        None,
    )
    .with_poll_interval(Duration::from_millis(10));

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
            {
                saw_late_progress = true;
            }
            AdapterEvent::ConversationState {
                run_state, model, ..
            } if run_state == "RUN_STATE_IDLE" => {
                final_state_model = model;
            }
            _ => {}
        }
    }
    assert!(saw_late_progress, "expected Progress with late resolved model");
    assert_eq!(final_state_model.as_deref(), Some("gemini-2.5-flash-lite"));
    server_task.await.unwrap();

    // 2. When requested model already equals its aligned tier (e.g. gemini-2.5-flash -> flash)
    //    despite High effort, CreateConversation 400 must NOT silently upgrade fallback to "pro".
    let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr2 = listener2.local_addr().unwrap();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_srv = Arc::clone(&attempts);

    let server_task2 = tokio::spawn(async move {
        let (mut sock, _) = listener2.accept().await.unwrap();
        attempts_srv.fetch_add(1, Ordering::SeqCst);
        let mut buf = vec![0u8; 8192];
        let _ = sock.read(&mut buf).await.unwrap();
        let body_str = serde_json::to_string(&json!({ "error": "flash disabled" })).unwrap();
        let http_resp = format!(
            "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body_str.len(),
            body_str
        );
        sock.write_all(http_resp.as_bytes()).await.unwrap();
    });

    let adapter2 = AntigravityConversationAdapter::with_endpoint(
        format!("http://{addr2}"),
        "csrf-no-upgrade",
        None,
    );
    let task2 = sample_task("t-no-upgrade", vec!["crates/**"], IsolationMode::SharedLock);
    let mut ctx2 = sample_ctx(PathBuf::from("."), task2);
    ctx2.model = Some("gemini-2.5-flash".to_string());
    ctx2.effort = Some(ReasoningEffort::High);

    let (tx2, _rx2) = mpsc::channel(16);
    let err = adapter2
        .execute(ctx2, tx2)
        .await
        .expect_err("aligned flash tier must not upgrade to pro on 400");
    assert!(err.to_string().contains("400"), "{err}");
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    server_task2.await.unwrap();
}

#[test]
fn codex_exec_and_app_server_build_resume_and_fork_commands() {
    let task = sample_task("t-codex-cont", vec!["src/**"], IsolationMode::SharedLock);
    let mut resume_ctx = sample_ctx(PathBuf::from("."), task.clone());
    resume_ctx.session_continuation = Some(SessionContinuation::Resume {
        session_id: "thread-prev-123".to_string(),
    });
    let resume_args = CodexExecAdapter::build_args(&resume_ctx);
    assert_eq!(&resume_args[0..3], &["exec", "resume", "--json"]);
    assert!(resume_args.contains(&"thread-prev-123".to_string()));
    assert!(!resume_args.contains(&"--cd".to_string()));
    assert!(!resume_args.contains(&"-s".to_string()));

    let mut fork_ctx = sample_ctx(PathBuf::from("."), task);
    fork_ctx.session_continuation = Some(SessionContinuation::Fork {
        session_id: "thread-parent-9".to_string(),
    });
    let fork_args = CodexExecAdapter::build_args(&fork_ctx);
    assert_eq!(&fork_args[0..3], &["exec", "fork", "--json"]);
    assert!(fork_args.contains(&"thread-parent-9".to_string()));
    assert!(!fork_args.contains(&"--cd".to_string()));
    assert!(!fork_args.contains(&"-s".to_string()));

    let started = CodexExecAdapter::parse_jsonl_line(
        "step-1",
        r#"{"type":"thread.started","thread_id":"thread-new-42"}"#,
    );
    match started {
        Some(AdapterEvent::ConversationState {
            conversation_id,
            run_state,
            ..
        }) => {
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
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = ENV_LOCK.lock().await;
    unsafe {
        std::env::set_var("OPENAI_API_KEY", "test-openai-key");
        std::env::set_var("GEMINI_API_KEY", "test-gemini-key");
    }

    async fn read_http_json_body(sock: &mut tokio::net::TcpStream) -> serde_json::Value {
        let mut raw = Vec::new();
        let mut chunk = [0u8; 4096];
        let header_end;
        loop {
            let n = sock.read(&mut chunk).await.unwrap();
            if n == 0 {
                header_end = None;
                break;
            }
            raw.extend_from_slice(&chunk[..n]);
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = Some(pos + 4);
                break;
            }
        }
        let body_start = match header_end {
            Some(pos) => pos,
            None => return serde_json::Value::Null,
        };
        let headers = String::from_utf8_lossy(&raw[..body_start]);
        let content_len = headers
            .lines()
            .find_map(|line| {
                let (name, val) = line.split_once(':')?;
                if name.trim().eq_ignore_ascii_case("content-length") {
                    val.trim().parse::<usize>().ok()
                } else {
                    None
                }
            })
            .unwrap_or(0);
        while raw.len() < body_start + content_len {
            let n = sock.read(&mut chunk).await.unwrap();
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&chunk[..n]);
        }
        serde_json::from_slice(&raw[body_start..body_start + content_len]).unwrap_or_default()
    }

    // 1. CodexApiAdapter: sends instructions, prompt_cache_key, previous_response_id; retries fresh on 404
    let openai_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let openai_addr = openai_listener.local_addr().unwrap();
    let openai_bodies = Arc::new(std::sync::Mutex::new(Vec::<serde_json::Value>::new()));
    let openai_bodies_srv = Arc::clone(&openai_bodies);

    let openai_server = tokio::spawn(async move {
        for idx in 0..2 {
            let (mut sock, _) = openai_listener.accept().await.unwrap();
            let body_json = read_http_json_body(&mut sock).await;
            openai_bodies_srv.lock().unwrap().push(body_json);

            let http_resp = if idx == 0 {
                let err_body = json!({"error": {"message": "previous_response_id expired"}}).to_string();
                format!(
                    "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    err_body.len(),
                    err_body
                )
            } else {
                let sse_body = concat!(
                    "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-fresh-99\"}}\n\n",
                    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"OK \"}\n\n",
                    "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-fresh-99\",\"model\":\"gpt-5-codex\",\"usage\":{\"input_tokens\":100,\"output_tokens\":10,\"input_tokens_details\":{\"cached_tokens\":80}}}}\n\n"
                );
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sse_body.len(),
                    sse_body
                )
            };
            sock.write_all(http_resp.as_bytes()).await.unwrap();
        }
    });

    let codex_api = CodexApiAdapter::new()
        .with_endpoint(format!("http://{openai_addr}/v1/responses"))
        .with_default_model("gpt-5-codex");
    let task_oai = sample_task("t-oai", vec!["src/**"], IsolationMode::SharedLock);
    let mut ctx_oai = sample_ctx(PathBuf::from("."), task_oai);
    ctx_oai.system_prompt = Some("Stable master & parent prefix".to_string());
    ctx_oai.prompt = "Delta task prompt".to_string();
    ctx_oai.metadata = json!({
        "fallback_full_prompt": "Stable master & parent prefix\n\nFull delta task prompt"
    });
    ctx_oai.cache_key = Some("lokiro:run-1:parent-1".to_string());
    ctx_oai.session_continuation = Some(SessionContinuation::Resume {
        session_id: "resp-stale-1".to_string(),
    });
    let (tx_oai, _rx_oai) = mpsc::channel(32);
    let oai_out = codex_api.execute(ctx_oai, tx_oai).await.unwrap();
    openai_server.await.unwrap();
    assert_eq!(oai_out.summary, "OK ");
    assert_eq!(
        oai_out.raw_output.unwrap()["conversation_id"],
        json!("resp-fresh-99")
    );
    let recorded_oai = openai_bodies.lock().unwrap();
    assert_eq!(recorded_oai.len(), 2);
    assert_eq!(recorded_oai[0]["instructions"], "Stable master & parent prefix");
    assert_eq!(recorded_oai[0]["input"], "Delta task prompt");
    assert_eq!(recorded_oai[0]["prompt_cache_key"], "lokiro:run-1:parent-1");
    assert_eq!(recorded_oai[0]["previous_response_id"], "resp-stale-1");
    assert_eq!(recorded_oai[1]["instructions"], "Stable master & parent prefix");
    assert_eq!(recorded_oai[1]["input"], "Full delta task prompt");
    assert!(recorded_oai[1].get("previous_response_id").is_none());

    // 2. GeminiApiAdapter: sends systemInstruction + multi-turn contents from conversation_history
    let gem_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gem_addr = gem_listener.local_addr().unwrap();
    let gem_body_cap = Arc::new(std::sync::Mutex::new(None::<serde_json::Value>));
    let gem_body_srv = Arc::clone(&gem_body_cap);

    let gem_server = tokio::spawn(async move {
        let (mut sock, _) = gem_listener.accept().await.unwrap();
        let body_json = read_http_json_body(&mut sock).await;
        *gem_body_srv.lock().unwrap() = Some(body_json);

        let resp_body = json!({
            "candidates": [{"content": {"parts": [{"text": "Gemini done"}]}}],
            "usageMetadata": {
                "promptTokenCount": 50,
                "cachedContentTokenCount": 30,
                "candidatesTokenCount": 12
            }
        })
        .to_string();
        let http_resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            resp_body.len(),
            resp_body
        );
        sock.write_all(http_resp.as_bytes()).await.unwrap();
    });

    let gemini_api = GeminiApiAdapter::new()
        .with_base_url(format!("http://{gem_addr}/v1beta"))
        .with_default_model("gemini-2.5-flash");
    let task_gem = sample_task("t-gem", vec!["src/**"], IsolationMode::SharedLock);
    let mut ctx_gem = sample_ctx(PathBuf::from("."), task_gem);
    ctx_gem.system_prompt = Some("Stable Gemini prefix".to_string());
    ctx_gem.conversation_history = vec![
        ConversationTurn {
            role: "user".to_string(),
            text: "Sibling 1 task".to_string(),
        },
        ConversationTurn {
            role: "model".to_string(),
            text: "Sibling 1 done".to_string(),
        },
    ];
    ctx_gem.prompt = "Sibling 2 task".to_string();
    let (tx_gem, _rx_gem) = mpsc::channel(16);
    let gem_out = gemini_api.execute(ctx_gem, tx_gem).await.unwrap();
    gem_server.await.unwrap();
    assert_eq!(gem_out.summary, "Gemini done");
    let recorded_gem = gem_body_cap.lock().unwrap().clone().unwrap();
    assert_eq!(
        recorded_gem["systemInstruction"]["parts"][0]["text"],
        "Stable Gemini prefix"
    );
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
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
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
                if n == 0 {
                    header_end = None;
                    break;
                }
                raw.extend_from_slice(&chunk[..n]);
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = Some(pos + 4);
                    break;
                }
            }
            let body_start = header_end.unwrap();
            let headers = String::from_utf8_lossy(&raw[..body_start]);
            let content_len = headers
                .lines()
                .find_map(|line| {
                    let (name, val) = line.split_once(':')?;
                    if name.trim().eq_ignore_ascii_case("content-length") {
                        val.trim().parse::<usize>().ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(0);
            while raw.len() < body_start + content_len {
                let n = sock.read(&mut chunk).await.unwrap();
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&chunk[..n]);
            }
            let body: serde_json::Value =
                serde_json::from_slice(&raw[body_start..body_start + content_len])
                    .unwrap_or_default();
            let cid = body["conversationId"].as_str().unwrap_or("");
            let resp_json = if cid == "conv-idle" {
                json!({
                    "conversation": {
                        "id": "conv-idle",
                        "state": {
                            "runState": "RUN_STATE_IDLE",
                            "summary": "Done while offline",
                            "model": "gemini-3.5-pro"
                        }
                    }
                })
            } else {
                let n = running_polls_srv.fetch_add(1, Ordering::SeqCst);
                if n < 2 {
                    json!({
                        "conversation": {
                            "id": "conv-running",
                            "state": {
                                "runState": "RUN_STATE_RUNNING",
                                "model": "gemini-3.5-pro"
                            }
                        }
                    })
                } else {
                    json!({
                        "conversation": {
                            "id": "conv-running",
                            "state": {
                                "runState": "RUN_STATE_IDLE",
                                "summary": "Finished after reattach",
                                "model": "gemini-3.5-pro"
                            }
                        }
                    })
                }
            };
            let body_str = resp_json.to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body_str.len(),
                body_str
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        }
    });

    let adapter =
        AntigravityConversationAdapter::with_endpoint(format!("http://{addr}"), "tok-1", None)
            .with_poll_interval(Duration::from_millis(15));

    // 1. Already RUN_STATE_IDLE conversation finishes cleanly without waiting.
    let (tx1, mut rx1) = mpsc::channel(16);
    let out1 = adapter
        .attach_and_wait(
            "step-1".to_string(),
            "task-1".to_string(),
            "conv-idle".to_string(),
            None,
            tx1,
        )
        .await
        .unwrap();
    assert_eq!(out1.summary, "Done while offline");
    assert_eq!(
        out1.raw_output.unwrap()["effective_model"],
        json!("gemini-3.5-pro")
    );
    let mut evs1 = Vec::new();
    while let Ok(ev) = rx1.try_recv() {
        evs1.push(ev);
    }
    assert!(evs1
        .iter()
        .any(|e| matches!(e, AdapterEvent::ConversationState { run_state, .. } if run_state == "RUN_STATE_IDLE")));

    // 2. Active RUN_STATE_RUNNING conversation polls until RUN_STATE_IDLE.
    let (tx2, mut rx2) = mpsc::channel(32);
    let out2 = adapter
        .attach_and_wait(
            "step-2".to_string(),
            "task-2".to_string(),
            "conv-running".to_string(),
            None,
            tx2,
        )
        .await
        .unwrap();
    assert_eq!(out2.summary, "Finished after reattach");
    assert_eq!(running_polls.load(Ordering::SeqCst), 3);
    let mut saw_running = false;
    let mut saw_idle = false;
    while let Ok(ev) = rx2.try_recv() {
        if let AdapterEvent::ConversationState { run_state, .. } = ev {
            if run_state == "RUN_STATE_RUNNING" {
                saw_running = true;
            } else if run_state == "RUN_STATE_IDLE" {
                saw_idle = true;
            }
        }
    }
    assert!(saw_running && saw_idle);

    srv.await.unwrap();
}

#[tokio::test]
async fn antigravity_default_uses_orchestrator_neon_and_falls_back_through_neon_high() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    // Non-preset orchestrator IDs must NOT be downgraded to "pro"
    let custom_orch = AntigravityConversationAdapter::resolve_model_with_effort(
        Some("gemini-pro-orchestrator-custom"),
        None,
    );
    assert_eq!(custom_orch.request_model, "gemini-pro-orchestrator-custom");
    assert_eq!(custom_orch.fallback_tier, AntigravityModelTier::Pro);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let attempted_models = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let attempted_srv = Arc::clone(&attempted_models);

    let srv = tokio::spawn(async move {
        // Expect 3 requests:
        // 1. CreateConversation with default "gemini-pro-orchestrator-neon" -> 400
        // 2. CreateConversation fallback to "gemini-4-neon-high" -> 200
        // 3. GetConversation -> RUN_STATE_IDLE
        for req_idx in 0..3 {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]).to_string();
            let body_raw = req_text.split("\r\n\r\n").nth(1).unwrap_or("");
            let body_json: serde_json::Value = serde_json::from_str(body_raw).unwrap_or_default();

            let (status_line, resp_body) = if req_text.contains("CreateConversation") {
                let model = body_json["model"].as_str().unwrap_or("").to_string();
                attempted_srv.lock().unwrap().push(model.clone());
                if req_idx == 0 {
                    assert_eq!(model, "gemini-pro-orchestrator-neon");
                    (
                        "HTTP/1.1 400 Bad Request",
                        json!({ "code": "invalid_argument", "message": "orchestrator unavailable" }),
                    )
                } else {
                    assert_eq!(model, "gemini-4-neon-high");
                    (
                        "HTTP/1.1 200 OK",
                        json!({
                            "conversation": {
                                "id": "conv-neon-fb",
                                "state": {
                                    "runState": "RUN_STATE_RUNNING",
                                    "updateTime": "2026-11-30T00:00:00Z",
                                    "summary": ""
                                }
                            }
                        }),
                    )
                }
            } else {
                (
                    "HTTP/1.1 200 OK",
                    json!({
                        "conversation": {
                            "id": "conv-neon-fb",
                            "state": {
                                "runState": "RUN_STATE_IDLE",
                                "updateTime": "2026-11-30T00:00:05Z",
                                "summary": "Completed on gemini-4-neon-high"
                            }
                        }
                    }),
                )
            };

            let body_str = serde_json::to_string(&resp_body).unwrap();
            let http_resp = format!(
                "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body_str.len(),
                body_str
            );
            sock.write_all(http_resp.as_bytes()).await.unwrap();
        }
    });

    let adapter = AntigravityConversationAdapter::with_endpoint(
        format!("http://{addr}"),
        "csrf-neon-fb",
        None,
    )
    .with_poll_interval(Duration::from_millis(15));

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
    assert_eq!(
        *attempted_models.lock().unwrap(),
        vec![
            "gemini-pro-orchestrator-neon".to_string(),
            "gemini-4-neon-high".to_string(),
        ]
    );

    srv.await.unwrap();
}

#[test]
fn antigravity_namespace_stripping_legacy_thinking_and_placeholder_aliases() {
    // Non-preset concrete models must strip namespace prefixes and infer effort from suffix
    let neon_low = AntigravityConversationAdapter::resolve_model_with_effort(
        Some("antigravity/gemini-4-neon-low"),
        None,
    );
    assert_eq!(neon_low.request_model, "gemini-4-neon-low");
    assert_eq!(neon_low.fallback_tier, AntigravityModelTier::Pro);
    assert_eq!(neon_low.effective_effort, ReasoningEffort::Low);

    let carbon_med = AntigravityConversationAdapter::resolve_model_with_effort(
        Some("models/gemini-4-carbon-medium"),
        None,
    );
    assert_eq!(carbon_med.request_model, "gemini-4-carbon-medium");
    assert_eq!(carbon_med.fallback_tier, AntigravityModelTier::Pro);
    assert_eq!(carbon_med.effective_effort, ReasoningEffort::Medium);

    // gemini-2.5-flash-thinking maps to flash tier instead of leaking to Antigravity's Gemini 3.5 Flash Lite
    let flash_thinking = AntigravityConversationAdapter::resolve_model_with_effort(
        Some("gemini-2.5-flash-thinking"),
        None,
    );
    assert_eq!(flash_thinking.request_model, "flash");
    assert_eq!(flash_thinking.fallback_tier, AntigravityModelTier::Flash);

    // Placeholder & human aliases resolve directly to Orchestrator Neon / Neon High
    for alias in [
        "MODEL_PLACEHOLDER_M537",
        "Orchestrator Gemini 4 Neon (High)",
        "orchestrator_neon",
    ] {
        let res = AntigravityConversationAdapter::resolve_model_with_effort(Some(alias), None);
        assert_eq!(res.request_model, "gemini-pro-orchestrator-neon", "alias={alias}");
    }
    let m532 = AntigravityConversationAdapter::resolve_model_with_effort(
        Some("MODEL_PLACEHOLDER_M532"),
        None,
    );
    assert_eq!(m532.request_model, "gemini-4-neon-high");
}

#[tokio::test]
async fn antigravity_transcript_actual_model_detects_substitution_including_large_tail() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let tmp_brain = std::env::temp_dir().join(format!(
        "lokiro-agy-brain-test-{}",
        uuid::Uuid::new_v4()
    ));
    let conv_id = "conv-transcript-detect";
    let logs_dir = tmp_brain
        .join(conv_id)
        .join(".system_generated")
        .join("logs");
    std::fs::create_dir_all(&logs_dir).unwrap();
    let transcript_path = logs_dir.join("transcript.jsonl");

    // Write > 80 KiB of padding entries followed by a real model turn in the tail.
    let mut initial_content = String::new();
    let pad_line = format!(
        "{{\"step_index\":0,\"type\":\"USER_INPUT\",\"content\":\"{}\"}}\n",
        "x".repeat(2048)
    );
    for _ in 0..45 {
        initial_content.push_str(&pad_line);
    }
    initial_content.push_str(
        "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"model\":\"gemini-4-neon-high\",\"input_tokens\":100,\"output_tokens\":20}\n",
    );
    std::fs::write(&transcript_path, &initial_content).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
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
                0 => json!({
                    "conversation": {
                        "id": conv_id,
                        "state": {
                            "runState": "RUN_STATE_RUNNING",
                            "updateTime": "2026-11-30T10:00:00Z",
                            "summary": ""
                        }
                    }
                }),
                1 => {
                    // After poll 1, append a new turn to verify fingerprint change picks up latest model.
                    let mut updated = std::fs::read_to_string(&transcript_for_srv).unwrap();
                    updated.push_str(
                        "{\"step_index\":2,\"type\":\"PLANNER_RESPONSE\",\"model\":\"gemini-pro-orchestrator-neon\",\"input_tokens\":200,\"output_tokens\":40}\n",
                    );
                    std::fs::write(&transcript_for_srv, updated).unwrap();
                    json!({
                        "conversation": {
                            "id": conv_id,
                            "state": {
                                "runState": "RUN_STATE_RUNNING",
                                "updateTime": "2026-11-30T10:00:02Z",
                                "summary": "Working..."
                            }
                        }
                    })
                }
                _ => json!({
                    "conversation": {
                        "id": conv_id,
                        "state": {
                            "runState": "RUN_STATE_IDLE",
                            "updateTime": "2026-11-30T10:00:05Z",
                            "summary": "Done"
                        }
                    }
                }),
            };
            let body_str = serde_json::to_string(&resp_body).unwrap();
            let http_resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body_str.len(),
                body_str
            );
            sock.write_all(http_resp.as_bytes()).await.unwrap();
        }
    });

    let adapter = AntigravityConversationAdapter::with_endpoint(
        format!("http://{addr}"),
        "csrf-transcript",
        None,
    )
    .with_poll_interval(Duration::from_millis(20))
    .with_brain_dir(&tmp_brain);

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
        {
            saw_resolved_progress = true;
        }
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
        let out = std::process::Command::new(resolve_git_binary())
            .args(args)
            .current_dir(cwd)
            .output()
            .expect("git command");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_git(&repo_root, &["init", "-b", "main"]);
    run_git(&repo_root, &["config", "user.email", "test@lokiro.local"]);
    run_git(&repo_root, &["config", "user.name", "Lokiro Tester"]);
    std::fs::write(repo_root.join("shared.txt"), "base line\n").unwrap();
    run_git(&repo_root, &["add", "-A"]);
    run_git(&repo_root, &["commit", "-m", "init"]);

    let mgr = WorktreeManager::new();
    let wt_a = mgr
        .create_worktree(&repo_root, "run-c", "task-a", Some("main"))
        .await
        .unwrap();
    let wt_b = mgr
        .create_worktree(&repo_root, "run-c", "task-b", Some("main"))
        .await
        .unwrap();

    std::fs::write(wt_a.worktree_path.join("shared.txt"), "base line\nchange from A\n").unwrap();
    let sha_a = mgr
        .commit_worktree_changes(&wt_a.worktree_path, "feat: A change")
        .await
        .unwrap()
        .unwrap();

    std::fs::write(wt_b.worktree_path.join("shared.txt"), "base line\nchange from B\n").unwrap();
    let _sha_b = mgr
        .commit_worktree_changes(&wt_b.worktree_path, "feat: B change")
        .await
        .unwrap()
        .unwrap();

    let outcome_a = mgr
        .merge_worktree_to_base_detailed(&repo_root, &wt_a.branch, "main")
        .await
        .unwrap();
    match outcome_a {
        MergeWorktreeOutcome::Merged { merged_files, .. } => {
            assert!(merged_files.contains(&"shared.txt".to_string()));
        }
        MergeWorktreeOutcome::Conflict(_) => panic!("expected clean merge for A"),
    }

    let outcome_b = mgr
        .merge_worktree_to_base_detailed(&repo_root, &wt_b.branch, "main")
        .await
        .unwrap();
    let details = match outcome_b {
        MergeWorktreeOutcome::Conflict(d) => d,
        MergeWorktreeOutcome::Merged { .. } => panic!("expected merge conflict for B"),
    };
    assert_eq!(details.conflicted_files.len(), 1);
    assert_eq!(details.conflicted_files[0].path, "shared.txt");
    assert!(details.conflicted_files[0].conflict_excerpt.contains("<<<<<<<"));
    assert!(
        details.conflicted_files[0]
            .target_commits
            .iter()
            .any(|c| c == &sha_a),
        "expected target_commits to include A's commit {sha_a}, got {:?}",
        details.conflicted_files[0].target_commits
    );
    // Repo root must remain completely clean after conflict abort
    assert!(mgr.list_dirty_paths(&repo_root).await.is_empty());

    // Prepare isolated conflict resolution inside wt_b
    let unmerged = mgr
        .prepare_conflict_resolution_worktree(&wt_b.worktree_path, "main")
        .await
        .unwrap();
    assert_eq!(unmerged, vec!["shared.txt".to_string()]);

    let remaining_before = mgr
        .find_remaining_conflict_markers(&wt_b.worktree_path, &unmerged)
        .await
        .unwrap();
    assert_eq!(remaining_before, vec!["shared.txt".to_string()]);

    std::fs::write(
        wt_b.worktree_path.join("shared.txt"),
        "base line\nchange from A\nchange from B\n",
    )
    .unwrap();
    let remaining_after = mgr
        .find_remaining_conflict_markers(&wt_b.worktree_path, &unmerged)
        .await
        .unwrap();
    assert!(remaining_after.is_empty());

    let diff_for_signoff = mgr
        .capture_conflict_resolution_diff(&wt_b.worktree_path, "main", &unmerged)
        .await
        .unwrap();
    assert!(diff_for_signoff.contains("+change from B"));

    let res_sha = mgr
        .commit_conflict_resolution(&wt_b.worktree_path, "merge: resolve conflict with A")
        .await
        .unwrap();
    assert!(!res_sha.is_empty());

    match mgr
        .merge_worktree_to_base_detailed(&repo_root, &wt_b.branch, "main")
        .await
        .unwrap()
    {
        MergeWorktreeOutcome::Merged { merged_files, .. } => {
            assert!(merged_files.contains(&"shared.txt".to_string()));
        }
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
        base_body.push_str(&format!(
            "line-{idx:04}: padding content for large file streaming conflict scan verification 0123456789\n"
        ));
    }
    let mut base_file = base_body.clone();
    base_file.push_str("tail-anchor-before\ntail-conflict-target = base\ntail-anchor-after\n");
    std::fs::write(repo_root.join("large.txt"), &base_file).unwrap();
    run_git_cmd(&repo_root, &["add", "-A"]).await;
    run_git_cmd(&repo_root, &["commit", "-m", "init large file"]).await;

    let mgr = WorktreeManager::new();
    let wt_a = mgr
        .create_worktree(&repo_root, "run-tail", "task-a", Some("main"))
        .await
        .unwrap();
    let wt_b = mgr
        .create_worktree(&repo_root, "run-tail", "task-b", Some("main"))
        .await
        .unwrap();

    let mut content_a = base_body.clone();
    content_a.push_str("tail-anchor-before\ntail-conflict-target = value_from_A\ntail-anchor-after\n");
    std::fs::write(wt_a.worktree_path.join("large.txt"), &content_a).unwrap();
    mgr.commit_worktree_changes(&wt_a.worktree_path, "feat: A tail edit")
        .await
        .unwrap();

    let mut content_b = base_body.clone();
    content_b.push_str("tail-anchor-before\ntail-conflict-target = value_from_B\ntail-anchor-after\n");
    std::fs::write(wt_b.worktree_path.join("large.txt"), &content_b).unwrap();
    mgr.commit_worktree_changes(&wt_b.worktree_path, "feat: B tail edit")
        .await
        .unwrap();

    assert!(matches!(
        mgr.merge_worktree_to_base_detailed(&repo_root, &wt_a.branch, "main")
            .await
            .unwrap(),
        MergeWorktreeOutcome::Merged { .. }
    ));

    let details = match mgr
        .merge_worktree_to_base_detailed(&repo_root, &wt_b.branch, "main")
        .await
        .unwrap()
    {
        MergeWorktreeOutcome::Conflict(d) => d,
        MergeWorktreeOutcome::Merged { .. } => panic!("expected tail conflict"),
    };

    assert_eq!(details.conflicted_files.len(), 1);
    let excerpt = &details.conflicted_files[0].conflict_excerpt;
    assert!(
        excerpt.len() <= 8 * 1024,
        "excerpt exceeded 8 KiB: {} bytes",
        excerpt.len()
    );
    assert!(excerpt.contains("<<<<<<<"), "excerpt missing start marker: {excerpt}");
    assert!(excerpt.contains("======="), "excerpt missing mid marker: {excerpt}");
    assert!(excerpt.contains(">>>>>>>"), "excerpt missing end marker: {excerpt}");
    assert!(excerpt.contains("value_from_A"), "excerpt missing A side: {excerpt}");
    assert!(excerpt.contains("value_from_B"), "excerpt missing B side: {excerpt}");
    assert!(excerpt.contains("1201: tail-anchor-before"), "excerpt missing line-numbered context: {excerpt}");
    assert!(
        !excerpt.starts_with("1: line-0001"),
        "excerpt should extract conflict block rather than file head"
    );

    // Abort when no merge is active should cleanly be a no-op.
    mgr.abort_worktree_merge(&wt_b.worktree_path).await.unwrap();

    // Prepare isolated merge in wt_b and verify streaming marker detection.
    let unmerged = mgr
        .prepare_conflict_resolution_worktree(&wt_b.worktree_path, "main")
        .await
        .unwrap();
    assert_eq!(unmerged, vec!["large.txt".to_string()]);

    let remaining = mgr
        .find_remaining_conflict_markers(&wt_b.worktree_path, &unmerged)
        .await
        .unwrap();
    assert_eq!(remaining, vec!["large.txt".to_string()]);

    let mut resolved = base_body;
    resolved.push_str("tail-anchor-before\ntail-conflict-target = combined_A_B\ntail-anchor-after\n");
    std::fs::write(wt_b.worktree_path.join("large.txt"), &resolved).unwrap();

    let remaining_after = mgr
        .find_remaining_conflict_markers(&wt_b.worktree_path, &unmerged)
        .await
        .unwrap();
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
    let wt_a = mgr
        .create_worktree(&repo_root, "run-batch", "task-a", Some("main"))
        .await
        .unwrap();
    let wt_b = mgr
        .create_worktree(&repo_root, "run-batch", "task-b", Some("main"))
        .await
        .unwrap();

    // Task A edits alpha.txt and beta.txt, merges into main.
    std::fs::write(wt_a.worktree_path.join("alpha.txt"), "alpha from A\n").unwrap();
    std::fs::write(wt_a.worktree_path.join("beta.txt"), "beta from A\n").unwrap();
    let sha_a = mgr
        .commit_worktree_changes(&wt_a.worktree_path, "feat: A edits alpha and beta")
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        mgr.merge_worktree_to_base_detailed(&repo_root, &wt_a.branch, "main")
            .await
            .unwrap(),
        MergeWorktreeOutcome::Merged { .. }
    ));

    // Task C branches from updated main, edits beta.txt and gamma.txt, merges into main.
    let wt_c = mgr
        .create_worktree(&repo_root, "run-batch", "task-c", Some("main"))
        .await
        .unwrap();
    std::fs::write(wt_c.worktree_path.join("beta.txt"), "beta from C\n").unwrap();
    std::fs::write(wt_c.worktree_path.join("gamma.txt"), "gamma from C\n").unwrap();
    let sha_c = mgr
        .commit_worktree_changes(&wt_c.worktree_path, "feat: C edits beta and gamma")
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        mgr.merge_worktree_to_base_detailed(&repo_root, &wt_c.branch, "main")
            .await
            .unwrap(),
        MergeWorktreeOutcome::Merged { .. }
    ));

    // Task B (branched from initial main) edits all three files conflictingly.
    std::fs::write(wt_b.worktree_path.join("alpha.txt"), "alpha from B\n").unwrap();
    std::fs::write(wt_b.worktree_path.join("beta.txt"), "beta from B\n").unwrap();
    std::fs::write(wt_b.worktree_path.join("gamma.txt"), "gamma from B\n").unwrap();
    mgr.commit_worktree_changes(&wt_b.worktree_path, "feat: B edits all three")
        .await
        .unwrap();

    let details = match mgr
        .merge_worktree_to_base_detailed(&repo_root, &wt_b.branch, "main")
        .await
        .unwrap()
    {
        MergeWorktreeOutcome::Conflict(d) => d,
        MergeWorktreeOutcome::Merged { .. } => panic!("expected multi-file conflict"),
    };

    assert_eq!(details.conflicted_files.len(), 3);
    let by_path: std::collections::HashMap<&str, &Vec<String>> = details
        .conflicted_files
        .iter()
        .map(|f| (f.path.as_str(), &f.target_commits))
        .collect();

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
    let wt = mgr
        .create_worktree(&repo_root, "run-bound", "task-1", Some("main"))
        .await
        .unwrap();

    // 1. Huge untracked UTF-8 file (with multi-byte Chinese characters across byte boundaries).
    let huge_utf8 = "中文测试内容-streaming-bounded-untracked-line\n".repeat(4000);
    std::fs::write(wt.worktree_path.join("huge_untracked.txt"), &huge_utf8).unwrap();

    let untracked_diff = mgr.capture_diff_summary(&wt.worktree_path).await.unwrap();
    assert!(untracked_diff.truncated);
    assert!(untracked_diff.patch.len() <= max_bytes);
    assert!(untracked_diff.patch.ends_with("... [truncated]"));
    assert!(
        !untracked_diff.patch.contains("Binary file"),
        "bounded UTF-8 read should not misclassify valid UTF-8 text as binary: {}",
        untracked_diff.patch
    );
    assert!(untracked_diff
        .changed_files
        .contains(&"huge_untracked.txt".to_string()));

    // 2. Huge tracked diff output exceeding max_patch_bytes (streaming git diff termination).
    let huge_tracked = "tracked-diff-streaming-line-0123456789abcdef\n".repeat(4000);
    std::fs::write(wt.worktree_path.join("big.txt"), &huge_tracked).unwrap();

    let tracked_diff = mgr.capture_diff_summary(&wt.worktree_path).await.unwrap();
    assert!(tracked_diff.truncated);
    assert!(tracked_diff.patch.len() <= max_bytes);
    assert!(tracked_diff.patch.ends_with("... [truncated]"));

    // 3. capture_conflict_resolution_diff also enforces streaming byte cap.
    let res_diff = mgr
        .capture_conflict_resolution_diff(
            &wt.worktree_path,
            "main",
            &["big.txt".to_string()],
        )
        .await
        .unwrap();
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

    let long_key_a =
        "lokiro:44b13fa6-6df1-46a7-8768-0955d21c8f7d:3766635d-dcb9-4635-a2e4-66500e2d0cfb";
    assert_eq!(long_key_a.len(), 80);
    let norm_a1 = CodexApiAdapter::normalize_prompt_cache_key(long_key_a);
    let norm_a2 = CodexApiAdapter::normalize_prompt_cache_key(long_key_a);
    assert_eq!(norm_a1, norm_a2, "normalization must be deterministic");
    assert!(
        norm_a1.len() <= MAX_PROMPT_CACHE_KEY_LEN,
        "normalized key exceeds 64 chars: {norm_a1}"
    );

    let long_key_b =
        "lokiro:44b13fa6-6df1-46a7-8768-0955d21c8f7d:00000000-dcb9-4635-a2e4-66500e2d0cfb";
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
    assert_eq!(
        start_req["params"]["developerInstructions"],
        "Stable Workspace Prefix"
    );
    assert_eq!(
        CodexAppServerAdapter::effective_turn_prompt(&fresh_ctx),
        "Implement delta task"
    );

    let mut resume_ctx = fresh_ctx.clone();
    resume_ctx.session_continuation = Some(SessionContinuation::Resume {
        session_id: "thread-existing-1".to_string(),
    });
    let (_, _, resume_req) = CodexAppServerAdapter::build_handshake_requests(&resume_ctx);
    assert_eq!(resume_req["method"], "thread/resume");
    assert!(
        resume_req["params"].get("developerInstructions").is_none(),
        "thread/resume must not re-inject developerInstructions: {resume_req}"
    );

    let mut fork_ctx = fresh_ctx.clone();
    fork_ctx.session_continuation = Some(SessionContinuation::Fork {
        session_id: "thread-parent-1".to_string(),
    });
    let (_, _, fork_req) = CodexAppServerAdapter::build_handshake_requests(&fork_ctx);
    assert_eq!(fork_req["method"], "thread/fork");
    assert!(
        fork_req["params"].get("developerInstructions").is_none(),
        "thread/fork must not re-inject developerInstructions: {fork_req}"
    );

    // 3. CodexExecAdapter handles fresh (idempotent) vs resume/fork (minimal delta only)
    let fresh_args_already_prefixed = CodexExecAdapter::build_args(&fresh_ctx);
    assert_eq!(
        fresh_args_already_prefixed.last().unwrap(),
        "Stable Workspace Prefix\n\nImplement delta task"
    );

    let mut fresh_delta_ctx = sample_ctx(PathBuf::from("."), task);
    fresh_delta_ctx.system_prompt = Some("Stable Workspace Prefix".to_string());
    fresh_delta_ctx.prompt = "Implement delta task".to_string();
    let fresh_args_joined = CodexExecAdapter::build_args(&fresh_delta_ctx);
    assert_eq!(
        fresh_args_joined.last().unwrap(),
        "Stable Workspace Prefix\n\nImplement delta task"
    );

    let resume_exec_args = CodexExecAdapter::build_args(&resume_ctx);
    assert_eq!(
        resume_exec_args.last().unwrap(),
        "Implement delta task",
        "resume exec must strip duplicated system_prompt and send minimal delta"
    );
    let fork_exec_args = CodexExecAdapter::build_args(&fork_ctx);
    assert_eq!(fork_exec_args.last().unwrap(), "Implement delta task");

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

    assert_eq!(
        AntigravityConversationAdapter::resolve_cache_stable_model(None, None).request_model,
        "gemini-4-neon-high"
    );
    assert_eq!(
        AntigravityConversationAdapter::resolve_cache_stable_model(
            Some("gemini-pro-orchestrator-neon"),
            None
        )
        .request_model,
        "gemini-4-neon-high"
    );
    assert_eq!(
        AntigravityConversationAdapter::resolve_cache_stable_model(Some("pro"), None)
            .request_model,
        "gemini-4-neon-high"
    );
    assert_eq!(
        AntigravityConversationAdapter::resolve_cache_stable_model(
            Some("gemini-pro-orchestrator"),
            None
        )
        .request_model,
        "gemini-4-carbon-high"
    );
    assert_eq!(
        AntigravityConversationAdapter::resolve_cache_stable_model(Some("flash"), None)
            .request_model,
        "gemini-3.8-flash-high"
    );
    assert_eq!(
        AntigravityConversationAdapter::resolve_cache_stable_model(
            Some("claude-sonnet-5-5-high"),
            None
        )
        .request_model,
        "claude-sonnet-5-5-high"
    );

    // 5. Idempotent prompt composition for Antigravity
    let p1 = AntigravityConversationAdapter::compose_prompt_with_system_prefix(
        Some("SYS PREFIX"),
        "DELTA",
    );
    assert_eq!(p1, "SYS PREFIX\n\nDELTA");
    let p2 = AntigravityConversationAdapter::compose_prompt_with_system_prefix(
        Some("SYS PREFIX"),
        &p1,
    );
    assert_eq!(p2, p1, "compose_prompt_with_system_prefix must be idempotent");
}

#[tokio::test]
async fn api_adapters_cache_retention_gemini_history_compaction_cached_content_fallback_and_agy_lock() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    static ENV_LOCK2: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = ENV_LOCK2.lock().await;
    unsafe {
        std::env::set_var("OPENAI_API_KEY", "test-openai-key-2");
        std::env::set_var("GEMINI_API_KEY", "test-gemini-key-2");
    }

    async fn read_json_body(sock: &mut tokio::net::TcpStream) -> serde_json::Value {
        let mut raw = Vec::new();
        let mut chunk = [0u8; 4096];
        let header_end;
        loop {
            let n = sock.read(&mut chunk).await.unwrap();
            if n == 0 {
                header_end = None;
                break;
            }
            raw.extend_from_slice(&chunk[..n]);
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = Some(pos + 4);
                break;
            }
        }
        let body_start = match header_end {
            Some(pos) => pos,
            None => return serde_json::Value::Null,
        };
        let headers = String::from_utf8_lossy(&raw[..body_start]);
        let content_len = headers
            .lines()
            .find_map(|line| {
                let (name, val) = line.split_once(':')?;
                if name.trim().eq_ignore_ascii_case("content-length") {
                    val.trim().parse::<usize>().ok()
                } else {
                    None
                }
            })
            .unwrap_or(0);
        while raw.len() < body_start + content_len {
            let n = sock.read(&mut chunk).await.unwrap();
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&chunk[..n]);
        }
        serde_json::from_slice(&raw[body_start..body_start + content_len]).unwrap_or_default()
    }

    // 1. CodexApiAdapter: normalizes 80-char key <=64, passes prompt_cache_retention, deduplicates input vs instructions
    let oai_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let oai_addr = oai_listener.local_addr().unwrap();
    let oai_cap = Arc::new(std::sync::Mutex::new(None::<serde_json::Value>));
    let oai_cap_srv = Arc::clone(&oai_cap);
    let oai_srv = tokio::spawn(async move {
        let (mut sock, _) = oai_listener.accept().await.unwrap();
        let body = read_json_body(&mut sock).await;
        *oai_cap_srv.lock().unwrap() = Some(body);
        let sse = "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-c1\",\"model\":\"gpt-5-codex\",\"output\":[{\"content\":[{\"text\":\"Done\"}]}]}}\n\n";
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            sse.len(),
            sse
        );
        sock.write_all(resp.as_bytes()).await.unwrap();
    });

    let codex_api = CodexApiAdapter::new()
        .with_endpoint(format!("http://{oai_addr}/v1/responses"))
        .with_default_model("gpt-5-codex");
    let task1 = sample_task("t-oai-cache", vec!["src/**"], IsolationMode::SharedLock);
    let mut ctx1 = sample_ctx(PathBuf::from("."), task1);
    ctx1.system_prompt = Some("Static Master Prefix".to_string());
    ctx1.prompt = "Static Master Prefix\n\nDelta prompt only".to_string();
    ctx1.cache_key = Some(
        "lokiro:44b13fa6-6df1-46a7-8768-0955d21c8f7d:3766635d-dcb9-4635-a2e4-66500e2d0cfb"
            .to_string(),
    );
    ctx1.metadata = json!({ "prompt_cache_retention": "24h" });
    let (tx1, _rx1) = mpsc::channel(16);
    codex_api.execute(ctx1, tx1).await.unwrap();
    oai_srv.await.unwrap();

    let oai_body = oai_cap.lock().unwrap().clone().unwrap();
    assert_eq!(oai_body["prompt_cache_retention"], "24h");
    assert_eq!(oai_body["instructions"], "Static Master Prefix");
    assert_eq!(
        oai_body["input"], "Delta prompt only",
        "CodexApiAdapter must not duplicate instructions inside input"
    );
    let sent_key = oai_body["prompt_cache_key"].as_str().unwrap();
    assert!(sent_key.len() <= 64, "sent prompt_cache_key > 64: {sent_key}");

    // 2. GeminiApiAdapter: history compaction + cachedContent 404 fallback to inline systemInstruction
    let huge_history: Vec<ConversationTurn> = (0..10)
        .map(|i| ConversationTurn {
            role: if i % 2 == 0 { "user" } else { "model" }.to_string(),
            text: format!("Turn {i} payload: {}", "z".repeat(400)),
        })
        .collect();
    let compacted = compact_gemini_conversation_history(&huge_history, 220);
    assert!(compacted.len() < huge_history.len());
    let compacted_tokens: usize = compacted
        .iter()
        .map(|t| lokiro_core::estimate_tokens(&t.text))
        .sum();
    assert!(
        compacted_tokens <= 220,
        "compacted history exceeded budget: {compacted_tokens} > 220"
    );
    assert!(compacted[0].text.starts_with("Turn 0"));
    assert!(compacted.last().unwrap().text.starts_with("Turn 9"));

    let gem_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gem_addr = gem_listener.local_addr().unwrap();
    let gem_bodies = Arc::new(std::sync::Mutex::new(Vec::<serde_json::Value>::new()));
    let gem_bodies_srv = Arc::clone(&gem_bodies);
    let gem_srv = tokio::spawn(async move {
        for idx in 0..2 {
            let (mut sock, _) = gem_listener.accept().await.unwrap();
            let body = read_json_body(&mut sock).await;
            gem_bodies_srv.lock().unwrap().push(body);
            let http_resp = if idx == 0 {
                let err = json!({"error": {"code": 404, "message": "cachedContent expired"}}).to_string();
                format!(
                    "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    err.len(),
                    err
                )
            } else {
                let ok = json!({
                    "candidates": [{"content": {"parts": [{"text": "Recovered inline"}]}}]
                })
                .to_string();
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    ok.len(),
                    ok
                )
            };
            sock.write_all(http_resp.as_bytes()).await.unwrap();
        }
    });

    let gem_api = GeminiApiAdapter::new()
        .with_base_url(format!("http://{gem_addr}/v1beta"))
        .with_default_model("gemini-2.5-flash")
        .with_max_history_tokens(220);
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

    let recorded_gem = gem_bodies.lock().unwrap();
    assert_eq!(recorded_gem.len(), 2);
    // Attempt 1 sent cachedContent and omitted systemInstruction
    assert_eq!(recorded_gem[0]["cachedContent"], "cachedContents/abc123");
    assert!(recorded_gem[0].get("systemInstruction").is_none());
    assert!(
        recorded_gem[0]["contents"].as_array().unwrap().len() < 11,
        "expected compacted contents array"
    );
    // Attempt 2 (after 404 fallback) removed cachedContent and restored inline systemInstruction
    assert!(recorded_gem[1].get("cachedContent").is_none());
    assert_eq!(
        recorded_gem[1]["systemInstruction"]["parts"][0]["text"],
        "Stable Gemini System Prefix"
    );

    // 3. AntigravityConversationAdapter cache-stable single-model locking via metadata & builder
    let agy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let agy_addr = agy_listener.local_addr().unwrap();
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
                agy_models_srv
                    .lock()
                    .unwrap()
                    .push(body_json["model"].as_str().unwrap_or("").to_string());
                json!({
                    "conversation": {
                        "id": "conv-stable-lock",
                        "model": body_json["model"],
                        "state": {
                            "runState": "RUN_STATE_RUNNING",
                            "updateTime": "2026-11-30T00:00:00Z",
                            "summary": ""
                        }
                    }
                })
            } else {
                json!({
                    "conversation": {
                        "id": "conv-stable-lock",
                        "state": {
                            "runState": "RUN_STATE_IDLE",
                            "updateTime": "2026-11-30T00:00:02Z",
                            "summary": "Locked OK"
                        }
                    }
                })
            };
            let body_str = resp_body.to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body_str.len(),
                body_str
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        }
    });

    // 3a: via builder `.with_prefer_cache_stable_model(true)`
    let agy_locked = AntigravityConversationAdapter::with_endpoint(
        format!("http://{agy_addr}"),
        "csrf-lock",
        None,
    )
    .with_poll_interval(Duration::from_millis(10))
    .with_prefer_cache_stable_model(true);
    let task3a = sample_task("t-agy-lock-a", vec!["src/**"], IsolationMode::SharedLock);
    let mut ctx3a = sample_ctx(PathBuf::from("."), task3a);
    ctx3a.model = Some("gemini-pro-orchestrator-neon".to_string());
    let (tx3a, _rx3a) = mpsc::channel(16);
    agy_locked.execute(ctx3a, tx3a).await.unwrap();

    // 3b: via `ctx.metadata["prefer_cache_stable_model"] == true`
    let agy_default = AntigravityConversationAdapter::with_endpoint(
        format!("http://{agy_addr}"),
        "csrf-lock",
        None,
    )
    .with_poll_interval(Duration::from_millis(10));
    let task3b = sample_task("t-agy-lock-b", vec!["src/**"], IsolationMode::SharedLock);
    let mut ctx3b = sample_ctx(PathBuf::from("."), task3b);
    ctx3b.model = Some("pro".to_string());
    ctx3b.metadata = json!({ "prefer_cache_stable_model": true });
    let (tx3b, _rx3b) = mpsc::channel(16);
    agy_default.execute(ctx3b, tx3b).await.unwrap();

    agy_srv.await.unwrap();
    assert_eq!(
        *agy_models.lock().unwrap(),
        vec![
            "gemini-4-neon-high".to_string(),
            "gemini-4-neon-high".to_string(),
        ]
    );
}

#[tokio::test]
async fn antigravity_conversation_injects_workspace_tag_and_title_prefix() {
    use serde_json::Value;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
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
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = Some(pos + 4);
                    break;
                }
            }
            let body_start = header_end.unwrap();
            let headers = String::from_utf8_lossy(&raw[..body_start]).to_string();
            let content_len = headers
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            while raw.len() < body_start + content_len {
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
            }
            let body_json: Value =
                serde_json::from_slice(&raw[body_start..body_start + content_len])
                    .unwrap_or(Value::Null);

            let resp_body = if req_idx == 0 {
                *captured_srv.lock().unwrap() = Some(body_json);
                json!({
                    "conversation": {
                        "id": "conv-ws-tag-1",
                        "state": {
                            "runState": "RUN_STATE_RUNNING",
                            "updateTime": "2026-12-01T00:00:00Z",
                            "summary": ""
                        }
                    }
                })
            } else {
                json!({
                    "conversation": {
                        "id": "conv-ws-tag-1",
                        "title": "Fix Payment Retry Flow",
                        "state": {
                            "runState": "RUN_STATE_IDLE",
                            "updateTime": "2026-12-01T00:00:02Z",
                            "summary": "Done"
                        }
                    }
                })
            };
            let body_str = serde_json::to_string(&resp_body).unwrap();
            let http_resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body_str.len(),
                body_str
            );
            sock.write_all(http_resp.as_bytes()).await.unwrap();
        }
    });

    let adapter =
        AntigravityConversationAdapter::with_endpoint(format!("http://{addr}"), "csrf-ws", None)
            .with_poll_interval(Duration::from_millis(20));

    let mut task = sample_task("t-ws-tag", vec!["src/**"], IsolationMode::SharedLock);
    task.title = "Very verbose raw user requirement sentence that should never override native Antigravity auto-titling".to_string();
    let mut ctx = sample_ctx(PathBuf::from("/tmp/atlas-payments"), task);
    ctx.workspace_id = "abcdef12-9999-4444-8888-000000000001".to_string();

    let (tx, mut rx) = mpsc::channel(32);
    let outcome = adapter.execute(ctx, tx).await.unwrap();
    assert_eq!(outcome.summary, "Done");
    assert_eq!(
        outcome
            .raw_output
            .as_ref()
            .and_then(|v| v.get("generated_title"))
            .and_then(Value::as_str),
        Some("Fix Payment Retry Flow"),
        "expected native generated_title extracted into raw_output"
    );

    let mut progress_msgs = Vec::new();
    while let Ok(evt) = rx.try_recv() {
        if let AdapterEvent::Progress { message, .. } = evt {
            progress_msgs.push(message);
        }
    }
    assert!(
        progress_msgs
            .iter()
            .all(|m| !m.contains("Very verbose raw user requirement")),
        "progress log should stay concise and not embed raw long task title: {progress_msgs:?}"
    );

    let create_req = captured_create
        .lock()
        .unwrap()
        .clone()
        .expect("CreateConversation payload should be captured");
    let tags: Vec<&str> = create_req["tags"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        tags.contains(&"workspace:abcdef12"),
        "expected workspace:<short_id> tag, got {tags:?}"
    );
    assert!(
        create_req.get("title").is_none(),
        "default CreateConversation must omit title to let Antigravity generate it natively, got {create_req}"
    );

    srv.await.unwrap();
}

#[tokio::test]
async fn antigravity_conversation_title_required_fallback_and_force_override() {
    use lokiro_runtime::antigravity::{
        compact_fallback_conversation_title, extract_generated_conversation_title,
    };
    use serde_json::Value;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    // 1. Unit checks for title extraction & compaction helpers
    assert_eq!(
        extract_generated_conversation_title(&json!({
            "title": "精简任务标题",
            "state": { "title": "Secondary", "summary": "New Conversation" }
        }))
        .as_deref(),
        Some("精简任务标题")
    );
    assert_eq!(
        extract_generated_conversation_title(&json!({
            "title": "[atlas] Lokiro: raw prompt",
            "state": { "title": "State Title Wins", "summary": "Fallback Summary" }
        }))
        .as_deref(),
        Some("State Title Wins")
    );
    assert_eq!(
        extract_generated_conversation_title(&json!({
            "state": { "summary": "Optimize DAG Scheduler" }
        }))
        .as_deref(),
        Some("Optimize DAG Scheduler")
    );
    assert_eq!(
        extract_generated_conversation_title(&json!({
            "state": { "summary": "[atlas] Lokiro: noisy" }
        })),
        None
    );
    assert_eq!(
        extract_generated_conversation_title(&json!({
            "state": { "summary": "Lokiro: noisy" }
        })),
        None
    );
    assert_eq!(
        extract_generated_conversation_title(&json!({
            "state": { "summary": "Done" }
        })),
        None
    );
    let compacted = compact_fallback_conversation_title(
        "[atlas-payments] Lokiro: [atlas-payments] Lokiro Shared (3 subtasks): 当前发起的任务和子任务标题过长且难读，希望复用原有的原生自动标题生成能力并且不要覆盖",
    );
    assert!(
        !compacted.contains("Lokiro") && !compacted.contains("[atlas-payments]"),
        "expected redundant prefixes stripped, got '{compacted}'"
    );
    assert!(
        compacted.chars().count() <= 24,
        "expected compact Chinese fallback title, got '{compacted}'"
    );

    // 2. Server requires `title` on CreateConversation -> 400 retry injects compact fallback title once
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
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
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = Some(pos + 4);
                    break;
                }
            }
            let body_start = header_end.unwrap();
            let headers = String::from_utf8_lossy(&raw[..body_start]).to_string();
            let content_len = headers
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            while raw.len() < body_start + content_len {
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
            }
            let body_json: Value =
                serde_json::from_slice(&raw[body_start..body_start + content_len])
                    .unwrap_or(Value::Null);

            let (status_line, resp_body) = match req_idx {
                0 => {
                    captured_srv.lock().unwrap().push(body_json);
                    (
                        "HTTP/1.1 400 Bad Request",
                        json!({ "code": "invalid_argument", "message": "title is required" }),
                    )
                }
                1 => {
                    captured_srv.lock().unwrap().push(body_json);
                    (
                        "HTTP/1.1 200 OK",
                        json!({
                            "conversation": {
                                "id": "conv-fallback-1",
                                "state": {
                                    "runState": "RUN_STATE_RUNNING",
                                    "updateTime": "2026-12-01T00:00:00Z",
                                    "summary": ""
                                }
                            }
                        }),
                    )
                }
                2 => (
                    "HTTP/1.1 200 OK",
                    json!({
                        "conversation": {
                            "id": "conv-fallback-1",
                            "state": {
                                "runState": "RUN_STATE_IDLE",
                                "updateTime": "2026-12-01T00:00:02Z",
                                "title": "优化任务标题展示",
                                "summary": "Completed task"
                            }
                        }
                    }),
                ),
                3 => {
                    captured_srv.lock().unwrap().push(body_json);
                    (
                        "HTTP/1.1 200 OK",
                        json!({
                            "conversation": {
                                "id": "conv-forced-1",
                                "state": {
                                    "runState": "RUN_STATE_RUNNING",
                                    "updateTime": "2026-12-01T00:00:00Z",
                                    "summary": ""
                                }
                            }
                        }),
                    )
                }
                _ => (
                    "HTTP/1.1 200 OK",
                    json!({
                        "conversation": {
                            "id": "conv-forced-1",
                            "title": "Explicit Override Title",
                            "state": {
                                "runState": "RUN_STATE_IDLE",
                                "updateTime": "2026-12-01T00:00:03Z",
                                "summary": "Finished"
                            }
                        }
                    }),
                ),
            };
            let body_str = serde_json::to_string(&resp_body).unwrap();
            let http_resp = format!(
                "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body_str.len(),
                body_str
            );
            sock.write_all(http_resp.as_bytes()).await.unwrap();
        }
    });

    let adapter =
        AntigravityConversationAdapter::with_endpoint(format!("http://{addr}"), "csrf-fb", None)
            .with_poll_interval(Duration::from_millis(15));

    // Case A: default omit -> 400 title required -> compact fallback retry
    let mut task_a = sample_task("t-fb-title", vec!["src/**"], IsolationMode::SharedLock);
    task_a.title = "[atlas] Lokiro: Refactor authentication middleware and normalize error payloads across every API gateway handler".to_string();
    let ctx_a = sample_ctx(PathBuf::from("/tmp/atlas"), task_a);
    let (tx_a, _rx_a) = mpsc::channel(16);
    let outcome_a = adapter.execute(ctx_a, tx_a).await.unwrap();
    assert_eq!(
        outcome_a
            .raw_output
            .as_ref()
            .and_then(|v| v.get("generated_title"))
            .and_then(Value::as_str),
        Some("优化任务标题展示")
    );
    assert_eq!(
        outcome_a
            .raw_output
            .as_ref()
            .and_then(|v| v.get("fallback_used"))
            .and_then(Value::as_bool),
        Some(false),
        "title-only retry should not mark model fallback_used=true"
    );

    // Case B: force_conversation_title=true sends cleaned title without `[ws] Lokiro:` prefix
    let task_b = sample_task("t-force-title", vec!["src/**"], IsolationMode::SharedLock);
    let mut ctx_b = sample_ctx(PathBuf::from("/tmp/atlas"), task_b);
    ctx_b.metadata = json!({
        "force_conversation_title": true,
        "conversation_title": "[atlas] Lokiro: Explicit Override Title"
    });
    let (tx_b, _rx_b) = mpsc::channel(16);
    let outcome_b = adapter.execute(ctx_b, tx_b).await.unwrap();
    assert_eq!(
        outcome_b
            .raw_output
            .as_ref()
            .and_then(|v| v.get("generated_title"))
            .and_then(Value::as_str),
        Some("Explicit Override Title")
    );

    srv.await.unwrap();

    let reqs = captured_reqs.lock().unwrap();
    assert_eq!(reqs.len(), 3);
    assert!(
        reqs[0].get("title").is_none(),
        "initial CreateConversation should omit title"
    );
    let retry_title = reqs[1]["title"]
        .as_str()
        .expect("retry after 400 title-required must include compact fallback title");
    assert!(
        !retry_title.starts_with("[atlas]") && !retry_title.contains("Lokiro:"),
        "fallback title must strip redundant prefixes, got '{retry_title}'"
    );
    assert!(
        retry_title.len() <= 50,
        "fallback title must be compacted, got '{retry_title}'"
    );
    assert_eq!(
        reqs[2]["title"].as_str(),
        Some("Explicit Override Title"),
        "force_conversation_title=true should send cleaned title without workspace prefix"
    );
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
    let wt = mgr
        .create_worktree(repo, "run-precommit1", "task-precommit1", None)
        .await
        .expect("create worktree 1");

    // Diverge on both worktree branch and main to create a conflict.
    std::fs::write(wt.worktree_path.join("shared.txt"), "worktree edit\n").unwrap();
    mgr.commit_worktree_changes(&wt.worktree_path, "worktree change")
        .await
        .expect("commit worktree 1");

    std::fs::write(repo.join("shared.txt"), "main edit\n").unwrap();
    run_git_cmd(repo, &["add", "-A"]).await;
    run_git_cmd(repo, &["commit", "-m", "main change"]).await;

    assert!(!mgr.is_branch_merged_into(repo, &wt.branch, "main").await);
    assert!(!mgr.is_target_merged_into_worktree(&wt.worktree_path, "main").await);

    let first_attempt = mgr
        .merge_worktree_to_base_detailed(repo, &wt.branch, "main")
        .await
        .expect("detailed merge outcome");
    assert!(matches!(first_attempt, MergeWorktreeOutcome::Conflict(_)));

    let unmerged = mgr
        .prepare_conflict_resolution_worktree(&wt.worktree_path, "main")
        .await
        .expect("prepare conflict");
    assert_eq!(unmerged, vec!["shared.txt".to_string()]);

    // Simulate an agent resolving conflicts AND pre-committing the merge inside the worktree.
    std::fs::write(
        wt.worktree_path.join("shared.txt"),
        "main edit\nworktree edit\n",
    )
    .unwrap();
    run_git_cmd(&wt.worktree_path, &["add", "-A"]).await;
    run_git_cmd(&wt.worktree_path, &["commit", "-m", "agent precommitted merge"]).await;

    assert!(mgr.is_target_merged_into_worktree(&wt.worktree_path, "main").await);

    // Calling prepare_conflict_resolution_worktree again on an already-resolved clean worktree
    // must return Ok(empty) cleanly without failing or aborting.
    let re_prepared = mgr
        .prepare_conflict_resolution_worktree(&wt.worktree_path, "main")
        .await
        .expect("re-prepare already resolved worktree");
    assert!(re_prepared.is_empty());

    // Calling commit_conflict_resolution when MERGE_HEAD is gone and tree is clean must return HEAD cleanly.
    let committed_sha = mgr
        .commit_conflict_resolution(&wt.worktree_path, "lokiro finalize conflict")
        .await
        .expect("commit precommitted conflict resolution");
    assert!(!committed_sha.is_empty());

    // Merge into main succeeds.
    let merged = mgr
        .merge_worktree_to_base_detailed(repo, &wt.branch, "main")
        .await
        .expect("merge resolved branch");
    let first_merge_sha = match merged {
        MergeWorktreeOutcome::Merged { merge_sha, .. } => merge_sha,
        other => panic!("expected Merged, got {other:?}"),
    };
    assert!(mgr.is_branch_merged_into(repo, &wt.branch, "main").await);

    // Idempotent second merge of an already-merged branch returns Merged with the same HEAD SHA.
    let merged_again = mgr
        .merge_worktree_to_base_detailed(repo, &wt.branch, "main")
        .await
        .expect("idempotent re-merge");
    match merged_again {
        MergeWorktreeOutcome::Merged {
            merge_sha,
            merged_files,
            ..
        } => {
            assert_eq!(merge_sha, first_merge_sha);
            assert!(merged_files.is_empty());
        }
        other => panic!("expected idempotent Merged, got {other:?}"),
    }

    // Also verify active MERGE_HEAD commits cleanly even when resolution matches one side identically.
    let wt2 = mgr
        .create_worktree(repo, "run-two00002", "task-two0002", None)
        .await
        .expect("create worktree 2");
    std::fs::write(wt2.worktree_path.join("shared.txt"), "branch 2 exact\n").unwrap();
    mgr.commit_worktree_changes(&wt2.worktree_path, "wt2 change")
        .await
        .expect("commit wt2");
    std::fs::write(repo.join("shared.txt"), "main override\n").unwrap();
    run_git_cmd(repo, &["add", "-A"]).await;
    run_git_cmd(repo, &["commit", "-m", "main override"]).await;

    let unmerged2 = mgr
        .prepare_conflict_resolution_worktree(&wt2.worktree_path, "main")
        .await
        .expect("prepare conflict 2");
    assert_eq!(unmerged2, vec!["shared.txt".to_string()]);
    // Resolve to match worktree HEAD (`ours`) identically!
    std::fs::write(wt2.worktree_path.join("shared.txt"), "branch 2 exact\n").unwrap();
    let merge_commit_sha = mgr
        .commit_conflict_resolution(&wt2.worktree_path, "resolve keeping ours")
        .await
        .expect("commit merge matching ours identically");
    assert!(!merge_commit_sha.is_empty());
    assert!(mgr.is_target_merged_into_worktree(&wt2.worktree_path, "main").await);
}

#[tokio::test]
async fn antigravity_adapter_handles_error_waiting_states_and_extracts_transcript_assistant_text() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    // 1. RUN_STATE_ERROR fails fast instead of polling forever.
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            for i in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 8192];
                let _ = sock.read(&mut buf).await.unwrap();
                let resp = if i == 0 {
                    json!({
                        "conversation": {
                            "id": "conv-err-1",
                            "state": { "runState": "RUN_STATE_RUNNING", "summary": "" }
                        }
                    })
                } else {
                    json!({
                        "conversation": {
                            "id": "conv-err-1",
                            "state": {
                                "runState": "RUN_STATE_ERROR",
                                "error": "model backend crashed"
                            }
                        }
                    })
                };
                let body = serde_json::to_string(&resp).unwrap();
                let http = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                sock.write_all(http.as_bytes()).await.unwrap();
            }
        });

        let adapter =
            AntigravityConversationAdapter::with_endpoint(format!("http://{addr}"), "csrf-err", None)
                .with_poll_interval(Duration::from_millis(10));
        let task = sample_task("t-err", vec!["src/**"], IsolationMode::SharedLock);
        let ctx = sample_ctx(PathBuf::from("."), task);
        let (tx, mut rx) = mpsc::channel(16);
        let err = adapter
            .execute(ctx, tx)
            .await
            .expect_err("RUN_STATE_ERROR must fail fast");
        let msg = err.to_string();
        assert!(msg.contains("RUN_STATE_ERROR"), "unexpected error: {msg}");
        assert!(msg.contains("model backend crashed"), "unexpected error: {msg}");
        let mut saw_error_state = false;
        while let Ok(evt) = rx.try_recv() {
            if let AdapterEvent::ConversationState { run_state, .. } = evt
                && run_state == "RUN_STATE_ERROR"
            {
                saw_error_state = true;
            }
        }
        assert!(saw_error_state, "expected ConversationState(RUN_STATE_ERROR)");
        srv.await.unwrap();
    }

    // 2. RUN_STATE_WAITING_FOR_USER emits ConversationState and breaks cleanly after bounded polls.
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            for i in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 8192];
                let _ = sock.read(&mut buf).await.unwrap();
                let resp = if i == 0 {
                    json!({
                        "conversation": {
                            "id": "conv-wait-1",
                            "state": { "runState": "RUN_STATE_RUNNING", "summary": "" }
                        }
                    })
                } else {
                    json!({
                        "conversation": {
                            "id": "conv-wait-1",
                            "state": {
                                "runState": "RUN_STATE_WAITING_FOR_USER",
                                "summary": "Waiting for user confirmation"
                            }
                        }
                    })
                };
                let body = serde_json::to_string(&resp).unwrap();
                let http = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                sock.write_all(http.as_bytes()).await.unwrap();
            }
        });

        let adapter = AntigravityConversationAdapter::with_endpoint(
            format!("http://{addr}"),
            "csrf-wait",
            None,
        )
        .with_poll_interval(Duration::from_millis(10))
        .with_waiting_state_max_polls(2);
        let task = sample_task("t-wait", vec!["src/**"], IsolationMode::SharedLock);
        let ctx = sample_ctx(PathBuf::from("."), task);
        let (tx, mut rx) = mpsc::channel(16);
        let err = adapter
            .execute(ctx, tx)
            .await
            .expect_err("RUN_STATE_WAITING_FOR_USER must fail after bounded polls");
        let msg = err.to_string();
        assert!(
            msg.contains("RUN_STATE_WAITING_FOR_USER"),
            "unexpected error: {msg}"
        );
        let mut saw_waiting_state = false;
        while let Ok(evt) = rx.try_recv() {
            if let AdapterEvent::ConversationState { run_state, .. } = evt
                && run_state == "RUN_STATE_WAITING_FOR_USER"
            {
                saw_waiting_state = true;
            }
        }
        assert!(
            saw_waiting_state,
            "expected ConversationState(RUN_STATE_WAITING_FOR_USER)"
        );
        srv.await.unwrap();
    }

    // 3. Transcript assistant text extraction populates raw_output["assistant_text"] and fills generic summary.
    {
        let tmp_brain = TempDirGuard::new("lokiro-tr-assist");
        let conv_id = "conv-transcript-assist-1";
        let logs_dir = tmp_brain
            .path
            .join(conv_id)
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&logs_dir).unwrap();
        let transcript_path = logs_dir.join("transcript.jsonl");

        let mut content = String::new();
        let pad_line = format!(
            "{{\"step_index\":0,\"type\":\"USER_INPUT\",\"content\":\"{}\"}}\n",
            "p".repeat(2048)
        );
        for _ in 0..40 {
            content.push_str(&pad_line);
        }
        content.push_str(
            "{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"model\":\"gemini-pro-orchestrator-neon\",\"tool_calls\":[{\"name\":\"read_file\"}]}\n",
        );
        content.push_str(
            "{\"step_index\":2,\"source\":\"MODEL\",\"type\":\"GENERIC\",\"content\":\"raw tool output must be ignored\"}\n",
        );
        content.push_str(
            "{\"step_index\":3,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"model\":\"gemini-pro-orchestrator-neon\",\"response\":\"{\\\"approved\\\": true, \\\"feedback\\\": \\\"Preserved all counterparty invariants.\\\"}\"}\n",
        );
        std::fs::write(&transcript_path, content).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            for i in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 8192];
                let _ = sock.read(&mut buf).await.unwrap();
                let resp = if i == 0 {
                    json!({
                        "conversation": {
                            "id": conv_id,
                            "state": { "runState": "RUN_STATE_RUNNING", "summary": "" }
                        }
                    })
                } else {
                    json!({
                        "conversation": {
                            "id": conv_id,
                            "state": {
                                "runState": "RUN_STATE_IDLE",
                                "updateTime": "2026-12-01T00:00:05Z",
                                "summary": "New Conversation"
                            }
                        }
                    })
                };
                let body = serde_json::to_string(&resp).unwrap();
                let http = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                sock.write_all(http.as_bytes()).await.unwrap();
            }
        });

        let adapter = AntigravityConversationAdapter::with_endpoint(
            format!("http://{addr}"),
            "csrf-tr",
            None,
        )
        .with_poll_interval(Duration::from_millis(10))
        .with_brain_dir(&tmp_brain.path);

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
    assert_eq!(
        normalize_antigravity_project_path("file:///D:/Users/Desktop/home/code/coding_space/"),
        "D:/Users/Desktop/home/code/coding_space"
    );
    assert_eq!(
        normalize_antigravity_project_path("file:///d%3A/Users/Desktop/home/code/coding_space"),
        "D:/Users/Desktop/home/code/coding_space"
    );
    assert_eq!(
        normalize_antigravity_project_path("file://localhost/D:/Users/My%20Project/"),
        "D:/Users/My Project"
    );
    assert_eq!(
        normalize_antigravity_project_path("file:///home/dev/beluga-claw/"),
        "/home/dev/beluga-claw"
    );
    assert_eq!(
        normalize_antigravity_project_path("file://fileserver/share/repo/"),
        "//fileserver/share/repo"
    );

    // Equivalent Windows paths & file:/// URIs match strictly
    assert!(antigravity_project_path_matches(
        r"D:\Users\Desktop\home\code\coding_space",
        "file:///d%3A/Users/Desktop/home/code/coding_space/"
    ));

    // Parent directory (beluga-claw) and child directory (lokiro) MUST NOT false-match!
    assert!(!antigravity_project_path_matches(
        r"D:\Users\Desktop\home\code\coding_space",
        r"D:\Users\Desktop\home\code\coding_space\lokiro"
    ));
    assert!(!antigravity_project_path_matches(
        r"D:\Users\Desktop\home\code\coding_space\lokiro",
        "file:///D:/Users/Desktop/home/code/coding_space"
    ));
}

#[test]
fn antigravity_cli_project_env_action_prevents_cross_workspace_leak() {
    let host_root = PathBuf::from(r"D:\Users\Desktop\home\code\coding_space\lokiro");
    let beluga_root = PathBuf::from(r"D:\Users\Desktop\home\code\coding_space");

    // 1. Explicit workspace binding always wins
    let task = sample_task("t-cli-1", vec!["src/**"], IsolationMode::ReadOnly);
    let mut ctx = sample_ctx(beluga_root.clone(), task);
    ctx.metadata = json!({ "antigravity_project_id": "proj-beluga" });
    assert_eq!(
        AntigravityCliAdapter::resolve_project_env_action(&ctx, Some(&host_root)),
        CliProjectEnvAction::Set("proj-beluga".to_string())
    );

    // 2. Non-host workspace without explicit binding removes inherited ANTIGRAVITY_PROJECT_ID
    ctx.metadata = json!({});
    assert_eq!(
        AntigravityCliAdapter::resolve_project_env_action(&ctx, Some(&host_root)),
        CliProjectEnvAction::Remove
    );

    // 3. Host workspace inherits ANTIGRAVITY_PROJECT_ID
    let task_host = sample_task("t-cli-2", vec!["src/**"], IsolationMode::ReadOnly);
    let ctx_host = sample_ctx(PathBuf::from("d:/users/desktop/home/code/coding_space/lokiro/"), task_host);
    assert_eq!(
        AntigravityCliAdapter::resolve_project_env_action(&ctx_host, Some(&host_root)),
        CliProjectEnvAction::Inherit
    );
}

async fn read_http_request(sock: &mut tokio::net::TcpStream) -> (String, String) {
    use tokio::io::AsyncReadExt;
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let mut content_length: Option<usize> = None;
    let mut header_end: Option<usize> = None;
    loop {
        let n = sock.read(&mut buf).await.unwrap();
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
        if header_end.is_none()
            && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
        {
            header_end = Some(pos + 4);
            let headers_str = String::from_utf8_lossy(&raw[..pos]);
            for line in headers_str.lines() {
                if let Some((k, v)) = line.split_once(':')
                    && k.trim().eq_ignore_ascii_case("content-length")
                {
                    content_length = v.trim().parse::<usize>().ok();
                }
            }
        }
        if let Some(end) = header_end {
            let need = content_length.unwrap_or(0);
            if raw.len() >= end + need {
                break;
            }
        }
    }
    let text = String::from_utf8_lossy(&raw).into_owned();
    let path = text
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap_or("")
        .to_string();
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_string())
        .unwrap_or_default();
    (path, body)
}

async fn write_http_json(sock: &mut tokio::net::TcpStream, status: &str, body: &serde_json::Value) {
    use tokio::io::AsyncWriteExt;
    let text = serde_json::to_string(body).unwrap();
    let http = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        text.len(),
        text
    );
    sock.write_all(http.as_bytes()).await.unwrap();
}

#[tokio::test]
async fn antigravity_conversation_explicit_binding_and_host_fast_path_take_precedence() {
    use tokio::net::TcpListener;

    let host_root = PathBuf::from(r"D:\Users\Desktop\home\code\coding_space\lokiro");
    let beluga_root = PathBuf::from(r"D:\Users\Desktop\home\code\coding_space");

    // 1. Explicit `antigravity_project_id` bypasses ListProjects/CreateProject (0 extra RPCs).
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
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
                    write_http_json(
                        &mut sock,
                        "200 OK",
                        &json!({
                            "conversation": {
                                "id": "conv-explicit-1",
                                "projectId": "proj-beluga-explicit",
                                "state": { "runState": "RUN_STATE_RUNNING", "summary": "" }
                            }
                        }),
                    )
                    .await;
                } else {
                    write_http_json(
                        &mut sock,
                        "200 OK",
                        &json!({
                            "conversation": {
                                "id": "conv-explicit-1",
                                "projectId": "proj-beluga-explicit",
                                "state": { "runState": "RUN_STATE_IDLE", "summary": "Done explicit" }
                            }
                        }),
                    )
                    .await;
                }
            }
            (seen_paths, sent_project_id)
        });

        let adapter = AntigravityConversationAdapter::with_endpoint(
            format!("http://{addr}"),
            "csrf-exp",
            Some("proj-lokiro-host".to_string()),
        )
        .with_host_workspace_root(&host_root)
        .with_auto_resolve_project(true)
        .with_poll_interval(Duration::from_millis(10));

        let task = sample_task("t-exp", vec!["src/**"], IsolationMode::GitWorktree);
        let mut ctx = sample_ctx(beluga_root.clone(), task);
        ctx.metadata = json!({
            "workspace_name": "beluga-claw",
            "antigravity_project_id": "proj-beluga-explicit"
        });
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
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let mut sent_project_id = None;
            for i in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (_path, body) = read_http_request(&mut sock).await;
                if i == 0 {
                    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
                    sent_project_id = parsed["projectId"].as_str().map(ToString::to_string);
                    write_http_json(
                        &mut sock,
                        "200 OK",
                        &json!({
                            "conversation": {
                                "id": "conv-host-1",
                                "projectId": "proj-lokiro-host",
                                "state": { "runState": "RUN_STATE_RUNNING", "summary": "" }
                            }
                        }),
                    )
                    .await;
                } else {
                    write_http_json(
                        &mut sock,
                        "200 OK",
                        &json!({
                            "conversation": {
                                "id": "conv-host-1",
                                "projectId": "proj-lokiro-host",
                                "state": { "runState": "RUN_STATE_IDLE", "summary": "Host done" }
                            }
                        }),
                    )
                    .await;
                }
            }
            sent_project_id
        });

        let adapter = AntigravityConversationAdapter::with_endpoint(
            format!("http://{addr}"),
            "csrf-host",
            Some("proj-lokiro-host".to_string()),
        )
        .with_host_workspace_root(&host_root)
        .with_auto_resolve_project(true)
        .with_poll_interval(Duration::from_millis(10));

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
    use tokio::net::TcpListener;

    let host_root = PathBuf::from(r"D:\Users\Desktop\home\code\coding_space\lokiro");
    let beluga_root = PathBuf::from(r"D:\Users\Desktop\home\code\coding_space");

    // 1. ListProjects returns both lokiro (child) and beluga-claw (parent via file:/// URI);
    //    adapter strictly matches beluga-claw and sends its projectId.
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let mut create_pid = None;
            let mut create_title = None;
            for i in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (path, body) = read_http_request(&mut sock).await;
                if i == 0 {
                    assert!(path.ends_with("/product.v1.ProjectService/ListProjects"));
                    write_http_json(
                        &mut sock,
                        "200 OK",
                        &json!({
                            "projects": [
                                {
                                    "id": "proj-lokiro",
                                    "name": "lokiro",
                                    "workspacePaths": ["D:/Users/Desktop/home/code/coding_space/lokiro"]
                                },
                                {
                                    "id": "proj-beluga",
                                    "name": "beluga-claw",
                                    "workspaceUris": ["file:///d%3A/Users/Desktop/home/code/coding_space/"]
                                }
                            ]
                        }),
                    )
                    .await;
                } else if i == 1 {
                    assert!(path.ends_with("/product.v1.ConversationService/CreateConversation"));
                    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
                    create_pid = parsed["projectId"].as_str().map(ToString::to_string);
                    create_title = parsed["title"].as_str().map(ToString::to_string);
                    write_http_json(
                        &mut sock,
                        "200 OK",
                        &json!({
                            "conversation": {
                                "id": "conv-match-1",
                                "projectId": "proj-beluga",
                                "state": { "runState": "RUN_STATE_RUNNING", "summary": "" }
                            }
                        }),
                    )
                    .await;
                } else {
                    write_http_json(
                        &mut sock,
                        "200 OK",
                        &json!({
                            "conversation": {
                                "id": "conv-match-1",
                                "projectId": "proj-beluga",
                                "state": { "runState": "RUN_STATE_IDLE", "summary": "Matched beluga" }
                            }
                        }),
                    )
                    .await;
                }
            }
            (create_pid, create_title)
        });

        let adapter = AntigravityConversationAdapter::with_endpoint(
            format!("http://{addr}"),
            "csrf-match",
            Some("proj-lokiro".to_string()),
        )
        .with_host_workspace_root(&host_root)
        .with_auto_resolve_project(true)
        .with_poll_interval(Duration::from_millis(10));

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
        assert!(
            create_title.is_none(),
            "default CreateConversation must omit title to preserve native Antigravity auto-titling, got: {create_title:?}"
        );
    }

    // 2. ListProjects misses beluga-claw -> CreateProject creates proj-created-beluga -> used in CreateConversation.
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let mut created_req_body = None;
            let mut conv_project_id = None;
            for i in 0..4 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (path, body) = read_http_request(&mut sock).await;
                match i {
                    0 => {
                        assert!(path.ends_with("/product.v1.ProjectService/ListProjects"));
                        write_http_json(
                            &mut sock,
                            "200 OK",
                            &json!({
                                "projects": [{
                                    "id": "proj-lokiro",
                                    "name": "lokiro",
                                    "workspacePaths": ["D:/Users/Desktop/home/code/coding_space/lokiro"]
                                }]
                            }),
                        )
                        .await;
                    }
                    1 => {
                        assert!(path.ends_with("/product.v1.ProjectService/CreateProject"));
                        created_req_body = serde_json::from_str::<serde_json::Value>(&body).ok();
                        write_http_json(
                            &mut sock,
                            "200 OK",
                            &json!({
                                "project": {
                                    "id": "proj-created-beluga",
                                    "name": "beluga-claw",
                                    "workspacePaths": ["D:/Users/Desktop/home/code/coding_space"]
                                }
                            }),
                        )
                        .await;
                    }
                    2 => {
                        assert!(path.ends_with("/product.v1.ConversationService/CreateConversation"));
                        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
                        conv_project_id = parsed["projectId"].as_str().map(ToString::to_string);
                        write_http_json(
                            &mut sock,
                            "200 OK",
                            &json!({
                                "conversation": {
                                    "id": "conv-created-1",
                                    "projectId": "proj-created-beluga",
                                    "state": { "runState": "RUN_STATE_RUNNING", "summary": "" }
                                }
                            }),
                        )
                        .await;
                    }
                    _ => {
                        write_http_json(
                            &mut sock,
                            "200 OK",
                            &json!({
                                "conversation": {
                                    "id": "conv-created-1",
                                    "projectId": "proj-created-beluga",
                                    "state": { "runState": "RUN_STATE_IDLE", "summary": "Created proj done" }
                                }
                            }),
                        )
                        .await;
                    }
                }
            }
            (created_req_body, conv_project_id)
        });

        let adapter = AntigravityConversationAdapter::with_endpoint(
            format!("http://{addr}"),
            "csrf-create",
            Some("proj-lokiro".to_string()),
        )
        .with_host_workspace_root(&host_root)
        .with_auto_resolve_project(true)
        .with_poll_interval(Duration::from_millis(10));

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
    use tokio::net::TcpListener;

    let host_root = PathBuf::from(r"D:\Users\Desktop\home\code\coding_space\lokiro");
    let beluga_root = PathBuf::from(r"D:\Users\Desktop\home\code\coding_space");

    // 1. Cross-workspace guard refuses silent fallback to host ANTIGRAVITY_PROJECT_ID when LS
    //    endpoints return 404/Unimplemented.
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            // Expect: ProjectService/ListProjects (404), ConversationService/ListProjects (404),
            // ConversationService/ListConversations (404), ProjectService/CreateProject (404)
            // and NO CreateConversation call!
            let mut called = Vec::new();
            for _ in 0..4 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (path, _body) = read_http_request(&mut sock).await;
                called.push(path);
                write_http_json(
                    &mut sock,
                    "404 Not Found",
                    &json!({ "code": "unimplemented", "message": "not implemented" }),
                )
                .await;
            }
            called
        });

        let adapter = AntigravityConversationAdapter::with_endpoint(
            format!("http://{addr}"),
            "csrf-guard",
            Some("proj-lokiro-host".to_string()),
        )
        .with_host_workspace_root(&host_root)
        .with_auto_resolve_project(true)
        .with_poll_interval(Duration::from_millis(10));

        let task = sample_task("t-guard", vec!["src/**"], IsolationMode::GitWorktree);
        let ctx = sample_ctx(beluga_root.clone(), task);
        let (tx, _rx) = mpsc::channel(16);
        let err = adapter
            .execute(ctx, tx)
            .await
            .expect_err("cross-workspace must refuse silent host project fallback");
        let msg = err.to_string();
        assert!(msg.contains("D:/Users/Desktop/home/code/coding_space"), "err={msg}");
        assert!(msg.contains("D:/Users/Desktop/home/code/coding_space/lokiro"), "err={msg}");
        assert!(msg.contains("proj-lokiro-host"), "err={msg}");
        assert!(msg.contains("antigravity_project_id"), "err={msg}");

        let called = srv.await.unwrap();
        assert!(
            !called.iter().any(|p| p.contains("CreateConversation")),
            "must never call CreateConversation with mismatched host project: {called:?}"
        );
    }

    // 2. Response projectId mismatch emits Progress warning and sets raw_output["project_mismatch"] = true.
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            for i in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (_path, _body) = read_http_request(&mut sock).await;
                if i == 0 {
                    write_http_json(
                        &mut sock,
                        "200 OK",
                        &json!({
                            "conversation": {
                                "id": "conv-mismatch-1",
                                "projectId": "proj-lokiro-host",
                                "state": { "runState": "RUN_STATE_RUNNING", "summary": "" }
                            }
                        }),
                    )
                    .await;
                } else {
                    write_http_json(
                        &mut sock,
                        "200 OK",
                        &json!({
                            "conversation": {
                                "id": "conv-mismatch-1",
                                "projectId": "proj-lokiro-host",
                                "state": { "runState": "RUN_STATE_IDLE", "summary": "Done wrong proj" }
                            }
                        }),
                    )
                    .await;
                }
            }
        });

        let adapter = AntigravityConversationAdapter::with_endpoint(
            format!("http://{addr}"),
            "csrf-mismatch",
            Some("proj-lokiro-host".to_string()),
        )
        .with_host_workspace_root(&host_root)
        .with_poll_interval(Duration::from_millis(10));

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
            {
                saw_warning = true;
            }
        }
        assert!(saw_warning, "expected mismatch warning Progress event");
        srv.await.unwrap();
    }
}
