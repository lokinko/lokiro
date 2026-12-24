mod common;

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::routing::post;
use chrono::Utc;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use lokiro_core::{
    AgentProvider, AgentTransport, IsolationMode, LokiroError, MasterContextDoc, RunMode,
    Workspace, WorkspaceProjectBindingStatus,
};
use lokiro_runtime::{ANTIGRAVITY_STANDALONE_PROJECT_ID, AntigravityConversationAdapter};
use lokiro_server::orchestrator::{
    TodoExecRequest, TodoWorkspaceTarget, execute_todo_in_workspace, resolve_todo_workspace_context,
};
use lokiro_server::state::{AntigravitySessionOverride, AppState, OrchestratorModelOverride};
use lokiro_server::workspace_path::resolve_local_workspace_root_path;
use lokiro_store::Store;

use common::{TempDirGuard, bind_mock};

fn mk_workspace(
    id: &str,
    name: &str,
    root_path: &str,
    default_isolation: IsolationMode,
    default_run_mode: RunMode,
    antigravity_project_id: Option<&str>,
) -> Workspace {
    let now = Utc::now();
    Workspace {
        id: id.to_string(),
        name: name.to_string(),
        root_path: root_path.to_string(),
        description: None,
        default_isolation,
        default_run_mode,
        default_execution_mode: lokiro_core::ExecutionMode::default(),
        antigravity_project_id: antigravity_project_id.map(ToString::to_string),
        created_at: now,
        updated_at: now,
    }
}

fn mk_context_doc(
    id: &str,
    workspace_id: &str,
    slug: &str,
    title: &str,
    content: &str,
    pinned: bool,
) -> MasterContextDoc {
    let now = Utc::now();
    MasterContextDoc {
        id: id.to_string(),
        workspace_id: workspace_id.to_string(),
        slug: slug.to_string(),
        title: title.to_string(),
        content: content.to_string(),
        version: 1,
        pinned,
        tags: Vec::new(),
        updated_by: "human_director".to_string(),
        created_at: now,
        updated_at: now,
    }
}

/// Scenario (a): Execute by existing `workspace_id`, verifying `working_dir`, `workspace_id`,
/// pinned Master Context injection (excluding unpinned docs), LLM usage telemetry, and audit
/// events (`todo.exec_started` & `todo.exec_completed`) persisted in SQLite.
#[tokio::test]
async fn todo_exec_by_existing_workspace_id_injects_working_dir_pinned_context_and_audit_events() {
    let tmp = TempDirGuard::new("lokiro-todo-exec-ws-id");
    let ws_dir = tmp.path.join("alpha-repo");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let expected_root = resolve_local_workspace_root_path(&ws_dir.to_string_lossy());

    let store = Store::in_memory().await.unwrap();
    let (state, _cmd_rx) = AppState::with_port(store, 17420);

    let ws = state
        .store
        .create_workspace(mk_workspace(
            "ws-alpha-1",
            "alpha-repo",
            &expected_root,
            IsolationMode::SharedLock,
            RunMode::Default,
            None,
        ))
        .await
        .unwrap();

    // Seed one pinned Master Context doc and one unpinned doc.
    state
        .store
        .create_context_doc(
            mk_context_doc(
                "doc-pinned-1",
                &ws.id,
                "release-rules",
                "Release Rules",
                "PINNED_INVARIANT: Always verify Cargo workspace tests before tagging.",
                true,
            ),
            "initial pinned doc",
        )
        .await
        .unwrap();
    state
        .store
        .create_context_doc(
            mk_context_doc(
                "doc-unpinned-1",
                &ws.id,
                "scratch-notes",
                "Scratch Notes",
                "UNPINNED_SECRET: Should never be injected automatically.",
                false,
            ),
            "initial unpinned doc",
        )
        .await
        .unwrap();

    // 1. Deterministic mock execution writes a mock artifact inside the bound workspace's working_dir.
    let mock_result = execute_todo_in_workspace(
        &state,
        TodoExecRequest {
            todo_id: "todo-alpha-001".to_string(),
            title: "Run nightly changelog check".to_string(),
            description: "Inspect repo notes and produce status output.".to_string(),
            source: "cron".to_string(),
            workspace_target: TodoWorkspaceTarget::WorkspaceId(ws.id.clone()),
            model_override: None,
            use_mock: true,
            metadata: json!({
                "mock_write_file": {
                    "relative_path": "artifacts/todo_check.txt",
                    "content": "executed inside alpha-repo"
                }
            }),
        },
    )
    .await
    .unwrap();

    assert!(mock_result.succeeded, "expected mock todo execution to succeed: {mock_result:?}");
    assert!(mock_result.error.is_none());
    assert_eq!(mock_result.todo_id, "todo-alpha-001");
    assert_eq!(mock_result.workspace_id.as_deref(), Some(ws.id.as_str()));
    assert!(!mock_result.workspace_created);
    assert_eq!(
        mock_result.normalized_root_path.as_deref(),
        Some(expected_root.as_str())
    );
    assert_eq!(mock_result.provider, AgentProvider::Mock);
    assert_eq!(mock_result.transport, AgentTransport::InProcess);
    assert!(!mock_result.summary.is_empty());

    // Confirm file write landed strictly inside the bound workspace's working_dir.
    let written = std::fs::read_to_string(ws_dir.join("artifacts/todo_check.txt")).unwrap();
    assert_eq!(written, "executed inside alpha-repo");

    // Confirm raw_output carries pinned doc metadata (only pinned doc, never unpinned).
    let raw = mock_result.raw_output.as_ref().expect("raw_output present");
    assert_eq!(raw["todo_context"]["pinned_doc_ids"], json!(["doc-pinned-1"]));
    assert_eq!(raw["todo_context"]["pinned_context_injected"], json!(true));
    let tags = raw["todo_context"]["conversation_tags"].as_array().unwrap();
    assert!(
        tags.iter().any(|t| t.as_str() == Some("todo:todo-alp")),
        "missing todo:<short_id> tag: {tags:?}"
    );

    // Confirm audit events & LLM usage telemetry were persisted on the bound workspace.
    let timeline = state
        .store
        .list_timeline(&ws.id, None, None, None, Some(100))
        .await
        .unwrap();
    let started_ev = timeline
        .iter()
        .find(|ev| ev.event_type == "todo.exec_started")
        .expect("todo.exec_started event persisted");
    assert_eq!(started_ev.payload["todo_id"], "todo-alpha-001");
    assert_eq!(started_ev.payload["workspace_id"], ws.id);
    assert_eq!(started_ev.payload["pinned_doc_ids"], json!(["doc-pinned-1"]));

    let completed_ev = timeline
        .iter()
        .find(|ev| ev.event_type == "todo.exec_completed")
        .expect("todo.exec_completed event persisted");
    assert_eq!(completed_ev.payload["todo_id"], "todo-alpha-001");
    assert_eq!(completed_ev.payload["provider"], "mock");
    assert_eq!(
        completed_ev.payload["changed_files"],
        json!(["artifacts/todo_check.txt"])
    );

    let usage_rows = state
        .store
        .list_llm_usage(&ws.id, None, None, Some(20))
        .await
        .unwrap();
    assert!(
        usage_rows.iter().any(|u| u.phase == "todo_exec" && u.step_id.as_deref() == Some("todo-todo-alp")),
        "expected todo_exec LLM usage record: {usage_rows:?}"
    );

    // 2. Live execution via mock Antigravity LS directly verifies the rendered prompt injects
    //    pinned Master Context content and excludes unpinned content.
    let captured_creates: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_srv = captured_creates.clone();
    let (ls_listener, ls_addr) = bind_mock().await;
    let ls_router = Router::new()
        .route(
            "/product.v1.ConversationService/CreateConversation",
            post(move |axum::Json(body): axum::Json<Value>| {
                let captured = captured_srv.clone();
                async move {
                    captured.lock().await.push(body);
                    axum::Json(json!({
                        "conversation": {
                            "id": "conv-alpha-pinned-1",
                            "state": { "runState": "RUN_STATE_RUNNING", "summary": "" }
                        }
                    }))
                }
            }),
        )
        .route(
            "/product.v1.ConversationService/GetConversation",
            post(|| async {
                axum::Json(json!({
                    "conversation": {
                        "id": "conv-alpha-pinned-1",
                        "state": {
                            "runState": "RUN_STATE_IDLE",
                            "updateTime": "2026-12-23T08:00:00Z",
                            "summary": "Verified release rules cleanly."
                        }
                    }
                }))
            }),
        );
    let ls_handle = tokio::spawn(async move {
        let _ = axum::serve(ls_listener, ls_router).await;
    });

    *state.antigravity_session_override.write().await = Some(AntigravitySessionOverride {
        ls_base_url: Some(format!("http://{ls_addr}")),
        csrf_token: Some("csrf-alpha".to_string()),
        host_project_id: None,
        host_workspace_root: Some(expected_root.clone()),
        local_discovery_paths: None,
    });
    *state.antigravity_conversation_override.write().await = Some(
        AntigravityConversationAdapter::with_endpoint(
            format!("http://{ls_addr}"),
            "csrf-alpha",
            None,
        )
        .with_poll_interval(Duration::from_millis(10)),
    );

    let live_res = execute_todo_in_workspace(
        &state,
        TodoExecRequest {
            todo_id: "todo-alpha-002".to_string(),
            title: "Audit pinned rules".to_string(),
            description: "Confirm pinned doc appears in system prompt.".to_string(),
            source: "webhook".to_string(),
            workspace_target: TodoWorkspaceTarget::WorkspaceId(ws.id.clone()),
            model_override: Some(OrchestratorModelOverride {
                provider: Some(AgentProvider::Antigravity),
                model: None,
                effort: None,
            }),
            use_mock: false,
            metadata: json!({ "event_ref": "gh-123" }),
        },
    )
    .await
    .unwrap();

    assert!(live_res.succeeded, "expected live todo execution to succeed: {live_res:?}");
    assert_eq!(live_res.conversation_id.as_deref(), Some("conv-alpha-pinned-1"));
    assert_eq!(live_res.summary, "Verified release rules cleanly.");

    let creates = captured_creates.lock().await;
    assert_eq!(creates.len(), 1);
    let prompt_text = creates[0]["prompt"][0]["text"].as_str().unwrap();
    assert!(
        prompt_text.contains("PINNED_INVARIANT: Always verify Cargo workspace tests before tagging."),
        "pinned Master Context must be injected into prompt: {prompt_text}"
    );
    assert!(
        !prompt_text.contains("UNPINNED_SECRET"),
        "unpinned docs must NOT be injected into prompt: {prompt_text}"
    );
    assert!(
        prompt_text.contains(&format!("Workspace Root Path: `{expected_root}`")),
        "workspace root path missing from prompt: {prompt_text}"
    );
    let create_tags = creates[0]["tags"].as_array().unwrap();
    assert!(
        create_tags.iter().any(|t| t.as_str() == Some("todo:todo-alp")),
        "missing todo:<short_id> conversation tag: {create_tags:?}"
    );

    ls_handle.abort();
}

/// Scenario (b): Execute by `working_path`, verifying idempotent workspace creation on first call
/// and reuse on subsequent calls with non-canonical slash/trailing-separator variants.
#[tokio::test]
async fn todo_exec_by_working_path_idempotently_resolves_or_creates_workspace() {
    let tmp = TempDirGuard::new("lokiro-todo-exec-path");
    let target_dir = tmp.path.join("beta-service");
    std::fs::create_dir_all(&target_dir).unwrap();
    let expected_norm = resolve_local_workspace_root_path(&target_dir.to_string_lossy());

    let store = Store::in_memory().await.unwrap();
    let (state, _cmd_rx) = AppState::with_port(store, 17421);

    // 1. First execution creates the workspace automatically.
    let raw_variant_1 = format!("{}/", target_dir.to_string_lossy());
    let first = execute_todo_in_workspace(
        &state,
        TodoExecRequest {
            todo_id: "todo-path-1".to_string(),
            title: "Bootstrap beta-service check".to_string(),
            description: "Resolve or create workspace by path.".to_string(),
            source: "api".to_string(),
            workspace_target: TodoWorkspaceTarget::WorkingPath {
                path: raw_variant_1,
                name: Some("beta-service".to_string()),
                default_isolation: Some(IsolationMode::SharedLock),
                default_run_mode: Some(RunMode::Turbo),
                antigravity_project_id: Some("proj-beta-1".to_string()),
            },
            model_override: None,
            use_mock: true,
            metadata: json!({
                "mock_write_file": {
                    "relative_path": "beta_output.log",
                    "content": "beta run #1"
                }
            }),
        },
    )
    .await
    .unwrap();

    assert!(first.succeeded);
    assert!(first.workspace_created, "first call should create workspace");
    let ws_id = first.workspace_id.clone().expect("workspace_id present");
    assert_eq!(first.normalized_root_path.as_deref(), Some(expected_norm.as_str()));
    assert_eq!(first.antigravity_project_id.as_deref(), Some("proj-beta-1"));

    let persisted = state.store.get_workspace(&ws_id).await.unwrap();
    assert_eq!(persisted.name, "beta-service");
    assert_eq!(persisted.default_isolation, IsolationMode::SharedLock);
    assert_eq!(persisted.default_run_mode, RunMode::Turbo);
    assert_eq!(persisted.antigravity_project_id.as_deref(), Some("proj-beta-1"));
    assert_eq!(
        std::fs::read_to_string(target_dir.join("beta_output.log")).unwrap(),
        "beta run #1"
    );

    // 2. Second execution with alternate separator formatting reuses the exact same workspace.
    let raw_variant_2 = expected_norm.replace('/', "\\");
    let second = execute_todo_in_workspace(
        &state,
        TodoExecRequest {
            todo_id: "todo-path-2".to_string(),
            title: "Follow-up beta-service check".to_string(),
            description: "Should idempotently reuse existing workspace.".to_string(),
            source: "api".to_string(),
            workspace_target: TodoWorkspaceTarget::WorkingPath {
                path: raw_variant_2,
                name: Some("ignored-duplicate-name".to_string()),
                default_isolation: Some(IsolationMode::GitWorktree),
                default_run_mode: Some(RunMode::Default),
                antigravity_project_id: None,
            },
            model_override: None,
            use_mock: true,
            metadata: json!({}),
        },
    )
    .await
    .unwrap();

    assert!(second.succeeded);
    assert!(!second.workspace_created, "second call must reuse existing workspace");
    assert_eq!(second.workspace_id.as_deref(), Some(ws_id.as_str()));
    assert_eq!(second.normalized_root_path.as_deref(), Some(expected_norm.as_str()));
    assert_eq!(second.antigravity_project_id.as_deref(), Some("proj-beta-1"));
    assert_eq!(state.store.list_workspaces().await.unwrap().len(), 1);

    let events = state
        .store
        .list_timeline(&ws_id, None, None, None, Some(100))
        .await
        .unwrap();
    let completed_count = events
        .iter()
        .filter(|e| e.event_type == "todo.exec_completed")
        .count();
    assert_eq!(completed_count, 2, "expected 2 completed audit events on reused workspace");
}

/// Scenario (c): Under `AntigravitySessionOverride`, verify:
/// 1. Host-matched workspace binding (`HostMatched`)
/// 2. Explicitly bound cross-host workspace propagates `antigravity_project_id` to `CreateConversation`
/// 3. Unbound cross-host workspace matching an LS project auto-resolves & writes back `antigravity_project_id`
/// 4. Unbound cross-host workspace with NO LS match exposes `outside-of-project` fallback hint and
///    omits `projectId` cleanly without leaking the host project ID.
#[tokio::test]
async fn todo_exec_antigravity_session_override_project_propagation_and_binding_evaluation() {
    let tmp = TempDirGuard::new("lokiro-todo-exec-agy");
    let host_dir = tmp.path.join("host-lokiro");
    let beluga_dir = tmp.path.join("beluga-bound");
    let auto_dir = tmp.path.join("gamma-auto-match");
    let standalone_dir = tmp.path.join("delta-standalone");
    for d in [&host_dir, &beluga_dir, &auto_dir, &standalone_dir] {
        std::fs::create_dir_all(d).unwrap();
    }

    let host_norm = resolve_local_workspace_root_path(&host_dir.to_string_lossy());
    let beluga_norm = resolve_local_workspace_root_path(&beluga_dir.to_string_lossy());
    let auto_norm = resolve_local_workspace_root_path(&auto_dir.to_string_lossy());
    let standalone_norm = resolve_local_workspace_root_path(&standalone_dir.to_string_lossy());

    let captured_creates: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_srv = captured_creates.clone();
    let conv_seq = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let conv_projects: Arc<Mutex<std::collections::HashMap<String, Option<String>>>> =
        Arc::new(Mutex::new(std::collections::HashMap::new()));
    let conv_projects_create = conv_projects.clone();
    let conv_projects_get = conv_projects.clone();

    let host_norm_ls = host_norm.clone();
    let beluga_norm_ls = beluga_norm.clone();
    let auto_norm_ls = auto_norm.clone();

    let (ls_listener, ls_addr) = bind_mock().await;
    let ls_router = Router::new()
        .route(
            "/product.v1.ProjectService/ListProjects",
            post(move || {
                let h = host_norm_ls.clone();
                let b = beluga_norm_ls.clone();
                let a = auto_norm_ls.clone();
                async move {
                    axum::Json(json!({
                        "projects": [
                            { "id": "proj-host-main", "name": "host-lokiro", "workspacePaths": [h] },
                            { "id": "proj-beluga-ls", "name": "beluga-bound", "workspacePaths": [b] },
                            { "id": "proj-gamma-ls", "name": "gamma-auto-match", "workspacePaths": [a] }
                        ]
                    }))
                }
            }),
        )
        .route(
            "/product.v1.ConversationService/CreateConversation",
            post(move |axum::Json(body): axum::Json<Value>| {
                let captured = captured_srv.clone();
                let seq = conv_seq.clone();
                let projects_map = conv_projects_create.clone();
                async move {
                    let n = seq.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                    let cid = format!("conv-todo-agy-{n}");
                    let pid = body.get("projectId").and_then(Value::as_str).map(ToString::to_string);
                    captured.lock().await.push(body);
                    projects_map.lock().await.insert(cid.clone(), pid.clone());
                    let returned_pid = pid.unwrap_or_else(|| ANTIGRAVITY_STANDALONE_PROJECT_ID.to_string());
                    axum::Json(json!({
                        "conversation": {
                            "id": cid,
                            "projectId": returned_pid,
                            "state": { "runState": "RUN_STATE_RUNNING", "summary": "" }
                        }
                    }))
                }
            }),
        )
        .route(
            "/product.v1.ConversationService/GetConversation",
            post(move |axum::Json(body): axum::Json<Value>| {
                let projects_map = conv_projects_get.clone();
                async move {
                    let cid = body["conversationId"].as_str().unwrap_or_default().to_string();
                    let pid = projects_map
                        .lock()
                        .await
                        .get(&cid)
                        .cloned()
                        .flatten()
                        .unwrap_or_else(|| ANTIGRAVITY_STANDALONE_PROJECT_ID.to_string());
                    axum::Json(json!({
                        "conversation": {
                            "id": cid,
                            "projectId": pid,
                            "state": {
                                "runState": "RUN_STATE_IDLE",
                                "updateTime": "2026-12-23T09:00:00Z",
                                "summary": format!("Completed conversation {cid}")
                            }
                        }
                    }))
                }
            }),
        );

    let ls_handle = tokio::spawn(async move {
        let _ = axum::serve(ls_listener, ls_router).await;
    });

    let store = Store::in_memory().await.unwrap();
    let (state, _cmd_rx) = AppState::with_port(store, 17422);

    *state.antigravity_session_override.write().await = Some(AntigravitySessionOverride {
        ls_base_url: Some(format!("http://{ls_addr}")),
        csrf_token: Some("csrf-todo-override".to_string()),
        host_project_id: Some("proj-host-main".to_string()),
        host_workspace_root: Some(host_norm.clone()),
        local_discovery_paths: None,
    });
    *state.antigravity_conversation_override.write().await = Some(
        AntigravityConversationAdapter::with_endpoint(
            format!("http://{ls_addr}"),
            "csrf-todo-override",
            Some("proj-host-main".to_string()),
        )
        .with_host_workspace_root(&host_norm)
        .with_auto_resolve_project(true)
        .with_poll_interval(Duration::from_millis(10)),
    );

    let ws_host = state
        .store
        .create_workspace(mk_workspace(
            "ws-host",
            "host-lokiro",
            &host_norm,
            IsolationMode::GitWorktree,
            RunMode::Default,
            None,
        ))
        .await
        .unwrap();
    let ws_beluga = state
        .store
        .create_workspace(mk_workspace(
            "ws-beluga",
            "beluga-bound",
            &beluga_norm,
            IsolationMode::GitWorktree,
            RunMode::Default,
            Some("proj-beluga-ls"),
        ))
        .await
        .unwrap();
    let ws_auto = state
        .store
        .create_workspace(mk_workspace(
            "ws-gamma",
            "gamma-auto-match",
            &auto_norm,
            IsolationMode::GitWorktree,
            RunMode::Default,
            None,
        ))
        .await
        .unwrap();
    let ws_standalone = state
        .store
        .create_workspace(mk_workspace(
            "ws-delta",
            "delta-standalone",
            &standalone_norm,
            IsolationMode::GitWorktree,
            RunMode::Default,
            None,
        ))
        .await
        .unwrap();

    // 1. HostMatched workspace resolves host_project_id cleanly.
    let host_ctx = resolve_todo_workspace_context(
        &state,
        &TodoWorkspaceTarget::WorkspaceId(ws_host.id.clone()),
    )
    .await
    .unwrap();
    let host_binding = host_ctx.project_binding.as_ref().expect("host binding");
    assert_eq!(host_binding.status, WorkspaceProjectBindingStatus::HostMatched);
    assert_eq!(host_ctx.antigravity_project_id.as_deref(), Some("proj-host-main"));

    // 2. Explicitly bound cross-host workspace evaluates as Bound and propagates projectId.
    let beluga_ctx = resolve_todo_workspace_context(
        &state,
        &TodoWorkspaceTarget::WorkspaceId(ws_beluga.id.clone()),
    )
    .await
    .unwrap();
    assert_eq!(
        beluga_ctx.project_binding.as_ref().unwrap().status,
        WorkspaceProjectBindingStatus::Bound
    );
    assert_eq!(
        beluga_ctx.antigravity_project_id.as_deref(),
        Some("proj-beluga-ls")
    );

    let beluga_res = execute_todo_in_workspace(
        &state,
        TodoExecRequest {
            todo_id: "todo-beluga-99".to_string(),
            title: "Triage Beluga alert".to_string(),
            description: "Investigate trace anomaly in beluga-bound.".to_string(),
            source: "alert".to_string(),
            workspace_target: TodoWorkspaceTarget::WorkspaceId(ws_beluga.id.clone()),
            model_override: Some(OrchestratorModelOverride {
                provider: Some(AgentProvider::Antigravity),
                model: None,
                effort: None,
            }),
            use_mock: false,
            metadata: json!({}),
        },
    )
    .await
    .unwrap();

    assert!(beluga_res.succeeded, "beluga_res: {beluga_res:?}");
    assert_eq!(beluga_res.antigravity_project_id.as_deref(), Some("proj-beluga-ls"));
    assert_eq!(beluga_res.conversation_id.as_deref(), Some("conv-todo-agy-1"));

    // 3. Unbound cross-host workspace matching LS project: resolve reports Mismatch + standalone hint,
    //    then execution auto-matches `proj-gamma-ls` and writes it back to the workspace!
    let auto_ctx = resolve_todo_workspace_context(
        &state,
        &TodoWorkspaceTarget::WorkspaceId(ws_auto.id.clone()),
    )
    .await
    .unwrap();
    let auto_binding = auto_ctx.project_binding.as_ref().unwrap();
    assert_eq!(auto_binding.status, WorkspaceProjectBindingStatus::Mismatch);
    assert_eq!(auto_binding.matched_project_id.as_deref(), Some("proj-gamma-ls"));
    assert!(
        auto_binding
            .warning
            .as_deref()
            .unwrap()
            .contains(ANTIGRAVITY_STANDALONE_PROJECT_ID),
        "cross-host unbound warning must include outside-of-project fallback hint: {:?}",
        auto_binding.warning
    );

    let auto_res = execute_todo_in_workspace(
        &state,
        TodoExecRequest {
            todo_id: "todo-gamma-77".to_string(),
            title: "Sync gamma docs".to_string(),
            description: "Auto-match gamma LS project and write back.".to_string(),
            source: "manual".to_string(),
            workspace_target: TodoWorkspaceTarget::WorkspaceId(ws_auto.id.clone()),
            model_override: Some(OrchestratorModelOverride {
                provider: Some(AgentProvider::Antigravity),
                model: None,
                effort: None,
            }),
            use_mock: false,
            metadata: json!({}),
        },
    )
    .await
    .unwrap();

    assert!(auto_res.succeeded, "auto_res: {auto_res:?}");
    assert_eq!(auto_res.antigravity_project_id.as_deref(), Some("proj-gamma-ls"));
    let updated_auto_ws = state.store.get_workspace(&ws_auto.id).await.unwrap();
    assert_eq!(
        updated_auto_ws.antigravity_project_id.as_deref(),
        Some("proj-gamma-ls"),
        "record_antigravity_project_outcome must auto-writeback resolved project ID"
    );

    // 4. Unbound cross-host workspace with NO LS match: warning guarantees `outside-of-project`
    //    fallback hint, and CreateConversation omits `projectId` instead of leaking `proj-host-main`!
    let standalone_ctx = resolve_todo_workspace_context(
        &state,
        &TodoWorkspaceTarget::WorkspaceId(ws_standalone.id.clone()),
    )
    .await
    .unwrap();
    let standalone_binding = standalone_ctx.project_binding.as_ref().unwrap();
    assert_eq!(standalone_binding.status, WorkspaceProjectBindingStatus::Mismatch);
    assert!(
        standalone_binding
            .warning
            .as_deref()
            .unwrap()
            .contains(ANTIGRAVITY_STANDALONE_PROJECT_ID),
        "expected outside-of-project fallback hint in warning: {:?}",
        standalone_binding.warning
    );

    let standalone_res = execute_todo_in_workspace(
        &state,
        TodoExecRequest {
            todo_id: "todo-delta-55".to_string(),
            title: "Inspect standalone delta".to_string(),
            description: "Must not leak host projectId.".to_string(),
            source: "manual".to_string(),
            workspace_target: TodoWorkspaceTarget::WorkspaceId(ws_standalone.id.clone()),
            model_override: Some(OrchestratorModelOverride {
                provider: Some(AgentProvider::Antigravity),
                model: None,
                effort: None,
            }),
            use_mock: false,
            metadata: json!({}),
        },
    )
    .await
    .unwrap();

    assert!(standalone_res.succeeded, "standalone_res: {standalone_res:?}");
    assert_eq!(
        standalone_res.antigravity_project_id.as_deref(),
        Some(ANTIGRAVITY_STANDALONE_PROJECT_ID)
    );

    let creates = captured_creates.lock().await;
    assert_eq!(creates.len(), 3);
    assert_eq!(creates[0]["projectId"], "proj-beluga-ls");
    assert_eq!(creates[1]["projectId"], "proj-gamma-ls");
    assert!(
        creates[2].get("projectId").is_none(),
        "cross-host workspace without LS project must omit projectId (standalone fallback), got: {}",
        creates[2]
    );
    assert!(
        creates[0]["tags"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t.as_str() == Some("todo:todo-bel")),
        "expected todo:<short_id> tag on beluga create request: {}",
        creates[0]
    );

    ls_handle.abort();
}

/// Scenario (d): `Unbound` To-Do runs safely in `IsolationMode::ReadOnly` independent context,
/// never writes to any workspace directory (even if `mock_write_file` is supplied), never leaks
/// host Antigravity `projectId`, and never triggers `audit_events` / `llm_usage_records` FK errors.
#[tokio::test]
async fn todo_exec_unbound_runs_read_only_isolated_without_cross_workspace_writes_or_fk_errors() {
    let tmp = TempDirGuard::new("lokiro-todo-exec-unbound");
    let other_ws_dir = tmp.path.join("unrelated-workspace");
    std::fs::create_dir_all(&other_ws_dir).unwrap();
    let other_norm = resolve_local_workspace_root_path(&other_ws_dir.to_string_lossy());

    let store = Store::in_memory().await.unwrap();
    let (state, _cmd_rx) = AppState::with_port(store, 17423);

    // Create an unrelated workspace so we can assert zero cross-workspace pollution.
    let other_ws = state
        .store
        .create_workspace(mk_workspace(
            "ws-unrelated",
            "unrelated-workspace",
            &other_norm,
            IsolationMode::GitWorktree,
            RunMode::Default,
            Some("proj-unrelated"),
        ))
        .await
        .unwrap();

    // 1. Context resolution for Unbound strictly yields ReadOnly & None workspace fields.
    let unbound_ctx = resolve_todo_workspace_context(&state, &TodoWorkspaceTarget::Unbound)
        .await
        .unwrap();
    assert!(unbound_ctx.workspace.is_none());
    assert!(!unbound_ctx.workspace_created);
    assert!(unbound_ctx.normalized_root_path.is_none());
    assert!(unbound_ctx.antigravity_project_id.is_none());
    assert!(unbound_ctx.project_binding.is_none());
    assert_eq!(unbound_ctx.isolation_mode, IsolationMode::ReadOnly);
    assert_eq!(unbound_ctx.run_mode, RunMode::Default);

    // 2. Mock execution strips `mock_write_file` under ReadOnly and causes zero FK errors or writes.
    let mock_res = execute_todo_in_workspace(
        &state,
        TodoExecRequest {
            todo_id: "todo-global-01".to_string(),
            title: "Summarize daily standup notes".to_string(),
            description: "Global lightweight event without workspace.".to_string(),
            source: "lark".to_string(),
            workspace_target: TodoWorkspaceTarget::Unbound,
            model_override: None,
            use_mock: true,
            metadata: json!({
                "mock_write_file": {
                    "relative_path": "should_not_exist.txt",
                    "content": "forbidden write"
                }
            }),
        },
    )
    .await
    .unwrap();

    assert!(mock_res.succeeded, "unbound mock todo must succeed: {mock_res:?}");
    assert!(mock_res.workspace_id.is_none());
    assert!(!mock_res.workspace_created);
    assert!(mock_res.normalized_root_path.is_none());
    assert!(mock_res.error.is_none());
    assert_eq!(
        mock_res.raw_output.as_ref().unwrap()["changed_files"],
        json!([]),
        "ReadOnly unbound todo must not write any files"
    );
    assert!(!other_ws_dir.join("should_not_exist.txt").exists());

    // Ensure zero todo audit events or usage records leaked into the unrelated workspace.
    let other_events = state
        .store
        .list_timeline(&other_ws.id, None, None, None, Some(100))
        .await
        .unwrap();
    assert!(
        !other_events.iter().any(|e| e.event_type.starts_with("todo.")),
        "unrelated workspace must not receive unbound todo audit events: {other_events:?}"
    );
    let other_usage = state
        .store
        .list_llm_usage(&other_ws.id, None, None, Some(20))
        .await
        .unwrap();
    assert!(other_usage.is_empty());

    // 3. Live Antigravity execution for Unbound under a host session override omits `projectId`
    //    (standalone outside-of-project), tags `todo:unbound` + `todo:<short_id>`, and avoids FK errors.
    let captured_creates: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_srv = captured_creates.clone();
    let (ls_listener, ls_addr) = bind_mock().await;
    let ls_router = Router::new()
        .route(
            "/product.v1.ConversationService/CreateConversation",
            post(move |axum::Json(body): axum::Json<Value>| {
                let captured = captured_srv.clone();
                async move {
                    captured.lock().await.push(body);
                    axum::Json(json!({
                        "conversation": {
                            "id": "conv-unbound-1",
                            "projectId": "outside-of-project",
                            "state": { "runState": "RUN_STATE_RUNNING", "summary": "" }
                        }
                    }))
                }
            }),
        )
        .route(
            "/product.v1.ConversationService/GetConversation",
            post(|| async {
                axum::Json(json!({
                    "conversation": {
                        "id": "conv-unbound-1",
                        "projectId": "outside-of-project",
                        "state": {
                            "runState": "RUN_STATE_IDLE",
                            "updateTime": "2026-12-23T10:00:00Z",
                            "summary": "Processed unbound global reminder safely."
                        }
                    }
                }))
            }),
        );
    let ls_handle = tokio::spawn(async move {
        let _ = axum::serve(ls_listener, ls_router).await;
    });

    *state.antigravity_session_override.write().await = Some(AntigravitySessionOverride {
        ls_base_url: Some(format!("http://{ls_addr}")),
        csrf_token: Some("csrf-unbound".to_string()),
        host_project_id: Some("proj-host-should-not-leak".to_string()),
        host_workspace_root: Some(other_norm),
        local_discovery_paths: None,
    });
    *state.antigravity_conversation_override.write().await = Some(
        AntigravityConversationAdapter::with_endpoint(
            format!("http://{ls_addr}"),
            "csrf-unbound",
            Some("proj-host-should-not-leak".to_string()),
        )
        .with_poll_interval(Duration::from_millis(10)),
    );

    let live_unbound = execute_todo_in_workspace(
        &state,
        TodoExecRequest {
            todo_id: "todo-global-02".to_string(),
            title: "Reminder triage".to_string(),
            description: "Classify inbox ping without touching any repo.".to_string(),
            source: "email".to_string(),
            workspace_target: TodoWorkspaceTarget::Unbound,
            model_override: Some(OrchestratorModelOverride {
                provider: Some(AgentProvider::Antigravity),
                model: None,
                effort: None,
            }),
            use_mock: false,
            metadata: json!({}),
        },
    )
    .await
    .unwrap();

    assert!(live_unbound.succeeded, "live_unbound: {live_unbound:?}");
    assert!(live_unbound.workspace_id.is_none());
    assert_eq!(live_unbound.conversation_id.as_deref(), Some("conv-unbound-1"));

    let creates = captured_creates.lock().await;
    assert_eq!(creates.len(), 1);
    assert!(
        creates[0].get("projectId").is_none(),
        "unbound todo must NEVER inherit host projectId, got: {}",
        creates[0]
    );
    let tags = creates[0]["tags"].as_array().unwrap();
    assert!(tags.iter().any(|t| t.as_str() == Some("todo:unbound")));
    assert!(tags.iter().any(|t| t.as_str() == Some("todo:todo-glo")));
    let prompt_text = creates[0]["prompt"][0]["text"].as_str().unwrap();
    assert!(prompt_text.contains("Isolation Mode: `read_only`"));

    ls_handle.abort();
}

/// Failure & validation coverage: unavailable runtime emits `todo.exec_failed` on bound workspaces
/// and returns structured `succeeded = false`; invalid inputs return typed `LokiroError`.
#[tokio::test]
async fn todo_exec_failure_emits_failed_audit_event_and_validates_inputs() {
    let tmp = TempDirGuard::new("lokiro-todo-exec-fail");
    let ws_dir = tmp.path.join("fail-repo");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let root_norm = resolve_local_workspace_root_path(&ws_dir.to_string_lossy());

    let store = Store::in_memory().await.unwrap();
    let (state, _cmd_rx) = AppState::with_port(store, 17424);

    let ws = state
        .store
        .create_workspace(mk_workspace(
            "ws-fail",
            "fail-repo",
            &root_norm,
            IsolationMode::SharedLock,
            RunMode::Default,
            None,
        ))
        .await
        .unwrap();

    // Missing adapter (Claude uses MCP pull only, no direct adapter).
    let res = execute_todo_in_workspace(
        &state,
        TodoExecRequest {
            todo_id: "todo-fail-1".to_string(),
            title: "Run on unavailable provider".to_string(),
            description: "Should fail gracefully with audit event.".to_string(),
            source: "manual".to_string(),
            workspace_target: TodoWorkspaceTarget::WorkspaceId(ws.id.clone()),
            model_override: Some(OrchestratorModelOverride {
                provider: Some(AgentProvider::Claude),
                model: None,
                effort: None,
            }),
            use_mock: false,
            metadata: json!({}),
        },
    )
    .await
    .unwrap();

    assert!(!res.succeeded);
    assert!(res.error.as_deref().is_some_and(|e| !e.is_empty()));
    assert_eq!(res.workspace_id.as_deref(), Some(ws.id.as_str()));

    let events = state
        .store
        .list_timeline(&ws.id, None, None, None, Some(50))
        .await
        .unwrap();
    assert!(events.iter().any(|e| e.event_type == "todo.exec_started"));
    let failed_ev = events
        .iter()
        .find(|e| e.event_type == "todo.exec_failed")
        .expect("todo.exec_failed event persisted");
    assert_eq!(failed_ev.payload["todo_id"], "todo-fail-1");

    // Validation & NotFound errors.
    let empty_title_err = execute_todo_in_workspace(
        &state,
        TodoExecRequest {
            todo_id: "todo-bad".to_string(),
            title: "   ".to_string(),
            ..Default::default()
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(empty_title_err, LokiroError::Validation(_)));

    let missing_ws_err = resolve_todo_workspace_context(
        &state,
        &TodoWorkspaceTarget::WorkspaceId("ws-does-not-exist".to_string()),
    )
    .await
    .unwrap_err();
    assert!(matches!(missing_ws_err, LokiroError::NotFound(_)));
}
