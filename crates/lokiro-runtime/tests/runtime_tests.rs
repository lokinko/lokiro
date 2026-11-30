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
    IsolationMode, LokiroError, LokiroResult, TaskNode, TaskStatus,
};
use lokiro_runtime::{
    AdapterEvent, AntigravityCliAdapter, AntigravityConnector, ApprovalBridge, ApprovalDecision,
    BoxFuture, CodexApiAdapter, CodexAppServerAdapter, CodexExecAdapter, ExecutionContext,
    GeminiApiAdapter, JsonRpcFrame, LeaseAcquireRequest, LeaseEvaluator, LeaseManager,
    MAX_CODEX_API_CONCURRENCY, MockAgentAdapter, MockAgentConfig, MockFileWrite,
    MockRuntimeCallbacks, RuntimeAdapter, WorktreeManager, detect_local_runtimes,
    format_codex_approval_response, parse_codex_approval_request, parse_codex_notification,
    parse_jsonrpc_frame,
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
        model: Some("gpt-4.1".to_string()),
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

async fn run_git_cmd(cwd: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new("git")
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
    assert!(exec_args.contains(&"mcp_servers.lokiro.url=\"http://127.0.0.1:8787/mcp\"".to_string()));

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
    assert!(MAX_CODEX_API_CONCURRENCY < 16);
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
