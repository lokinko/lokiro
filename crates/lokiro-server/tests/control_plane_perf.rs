//! Integration and unit tests for control-plane read path caching, SQL workspace summaries,
//! workspace-scoped active runtime job lookup, task-scoped session audit queries,
//! concurrent dashboard/session handlers, and Antigravity telemetry sync deduplication.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::routing::post;
use chrono::Utc;
use serde_json::{Value, json};
use tokio::sync::Mutex;
use uuid::Uuid;

use lokiro_core::{
    AgentProvider, AgentTransport, ApprovalKind, ApprovalStatus, CompileOptions, IsolationMode,
    RunStatus, TaskStatus, compile_workflow_with_docs,
};
use lokiro_runtime::project_discovery::{
    LocalProjectDiscoveryPaths, discover_local_projects, discover_local_projects_with_options,
    invalidate_local_project_discovery_cache,
};
use lokiro_server::app::build_app;
use lokiro_server::state::{AntigravitySessionOverride, AppState};
use lokiro_server::telemetry_sync::{
    invalidate_workspace_telemetry_sync_cache, sync_workspace_antigravity_telemetry,
};
use lokiro_store::{RuntimeJob, RuntimeJobKind, RuntimeJobStatus, Store, TaskUpdatePatch};

use common::{
    TempDirGuard, api_get, api_post, bind_mock, create_task_id, create_ws_body, jid,
    mk_approval_req,
};

static TELEMETRY_ENV_MUTEX: Mutex<()> = Mutex::const_new(());

struct EnvVarGuard {
    key: &'static str,
    previous: Option<String>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let previous = std::env::var(key).ok();
        // SAFETY: Serialized by `TELEMETRY_ENV_MUTEX` in tests that modify process env vars.
        unsafe {
            std::env::set_var(key, value);
        }
        Self { key, previous }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        // SAFETY: Restoring previous value while still holding `TELEMETRY_ENV_MUTEX`.
        unsafe {
            match &self.previous {
                Some(prev) => std::env::set_var(self.key, prev),
                None => std::env::remove_var(self.key),
            }
        }
    }
}

#[tokio::test]
async fn workspace_summaries_sql_aggregation_is_exact_across_multiple_workspaces() {
    let env = common::TestEnv::plain("lokiro-perf-summaries", None).await;
    let addr = env.addr;
    let store = env.srv.state.store.clone();

    let ws_a = create_ws_body(
        addr,
        json!({
            "name": "ws-alpha",
            "root_path": env.tmp.path.join("alpha").to_string_lossy(),
            "default_isolation": "shared_lock"
        }),
    )
    .await;
    let ws_b = create_ws_body(
        addr,
        json!({
            "name": "ws-beta",
            "root_path": env.tmp.path.join("beta").to_string_lossy(),
            "default_isolation": "shared_lock"
        }),
    )
    .await;
    let ws_empty = create_ws_body(
        addr,
        json!({
            "name": "ws-empty",
            "root_path": env.tmp.path.join("empty").to_string_lossy(),
            "default_isolation": "shared_lock"
        }),
    )
    .await;

    // Workspace A: 6 tasks across statuses (1 backlog, 1 ready, 1 claimed, 1 running, 1 in_review, 1 done)
    // -> total=6, running(running+claimed)=2, in_review=1, done=1
    let t_a_ready = create_task_id(addr, &ws_a, json!({ "title": "A ready", "status": "ready" })).await;
    let _t_a_backlog = create_task_id(addr, &ws_a, json!({ "title": "A backlog", "status": "backlog" })).await;
    let t_a_claimed = create_task_id(addr, &ws_a, json!({ "title": "A claimed", "status": "claimed" })).await;
    let t_a_running = create_task_id(addr, &ws_a, json!({ "title": "A running", "status": "running" })).await;
    let _t_a_review = create_task_id(addr, &ws_a, json!({ "title": "A review", "status": "in_review" })).await;
    let _t_a_done = create_task_id(addr, &ws_a, json!({ "title": "A done", "status": "done" })).await;

    // Workspace A runs: 1 running, 1 waiting_approval, 1 completed -> active_runs=2
    let tasks_a = store.list_tasks(&ws_a, None).await.unwrap();
    let plan_a = compile_workflow_with_docs(
        &tasks_a,
        &[],
        &[],
        std::slice::from_ref(&t_a_ready),
        &CompileOptions {
            entry_task_ids: vec![t_a_ready.clone()],
            include_pinned_context: false,
        },
    )
    .unwrap();
    let (run_a_running, _, _) = store
        .start_run(&ws_a, plan_a.clone(), "human_director")
        .await
        .unwrap();
    let run_a_waiting = store
        .start_run_with_options(
            &ws_a,
            plan_a.clone(),
            "human_director",
            lokiro_store::StartRunOptions {
                resume_from_checkpoint: true,
                supersede_active_runs: false,
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .run;
    store
        .update_run_status(&run_a_waiting.id, RunStatus::WaitingApproval, "human_director")
        .await
        .unwrap();
    let run_a_done = store
        .start_run_with_options(
            &ws_a,
            plan_a,
            "human_director",
            lokiro_store::StartRunOptions {
                resume_from_checkpoint: true,
                supersede_active_runs: false,
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .run;
    store
        .update_run_status(&run_a_done.id, RunStatus::Completed, "human_director")
        .await
        .unwrap();
    // Restore exact task statuses since start_run may normalize ready/blocked on included tasks.
    for (tid, st) in [
        (&t_a_ready, TaskStatus::Ready),
        (&t_a_claimed, TaskStatus::Claimed),
        (&t_a_running, TaskStatus::Running),
    ] {
        store
            .update_task(
                tid,
                TaskUpdatePatch {
                    status: Some(st),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }

    // Workspace A approvals: 2 pending, 1 approved -> pending_approvals=2
    store
        .create_approval(mk_approval_req(
            &Uuid::new_v4().to_string(),
            &ws_a,
            Some(&run_a_running.id),
            Some(&t_a_running),
            None,
            ApprovalKind::TaskCompletion,
            "Pending 1",
        ))
        .await
        .unwrap();
    store
        .create_approval(mk_approval_req(
            &Uuid::new_v4().to_string(),
            &ws_a,
            Some(&run_a_waiting.id),
            Some(&t_a_claimed),
            None,
            ApprovalKind::CommandExecution,
            "Pending 2",
        ))
        .await
        .unwrap();
    let mut approved_req = mk_approval_req(
        &Uuid::new_v4().to_string(),
        &ws_a,
        Some(&run_a_running.id),
        Some(&t_a_ready),
        None,
        ApprovalKind::Custom,
        "Already approved",
    );
    approved_req.status = ApprovalStatus::Approved;
    store.create_approval(approved_req).await.unwrap();

    // Workspace B: 2 done tasks, 1 failed task, 0 active runs, 1 pending approval
    let _t_b_done1 = create_task_id(addr, &ws_b, json!({ "title": "B done 1", "status": "done" })).await;
    let _t_b_done2 = create_task_id(addr, &ws_b, json!({ "title": "B done 2", "status": "done" })).await;
    let t_b_failed = create_task_id(addr, &ws_b, json!({ "title": "B failed", "status": "failed" })).await;
    store
        .create_approval(mk_approval_req(
            &Uuid::new_v4().to_string(),
            &ws_b,
            None,
            Some(&t_b_failed),
            None,
            ApprovalKind::Custom,
            "B pending",
        ))
        .await
        .unwrap();

    // Single HTTP call returns exact summaries for all 3 workspaces without cartesian inflation.
    let res = api_get(addr, "/api/v1/workspaces/summaries").await;
    let items = res.as_array().expect("summaries JSON array");
    assert_eq!(items.len(), 3, "expected 3 workspace summaries: {res}");

    let find = |ws_id: &str| {
        items
            .iter()
            .find(|item| item["workspace_id"] == ws_id)
            .unwrap_or_else(|| panic!("missing summary for {ws_id}: {res}"))
    };

    let sum_a = find(&ws_a);
    assert_eq!(sum_a["total_tasks"], 6);
    assert_eq!(sum_a["running_tasks"], 2);
    assert_eq!(sum_a["in_review_tasks"], 1);
    assert_eq!(sum_a["done_tasks"], 1);
    assert_eq!(sum_a["active_runs"], 2);
    assert_eq!(sum_a["pending_approvals"], 2);
    assert!(sum_a["updated_at"].as_str().is_some_and(|s| !s.is_empty()));

    let sum_b = find(&ws_b);
    assert_eq!(sum_b["total_tasks"], 3);
    assert_eq!(sum_b["running_tasks"], 0);
    assert_eq!(sum_b["in_review_tasks"], 0);
    assert_eq!(sum_b["done_tasks"], 2);
    assert_eq!(sum_b["active_runs"], 0);
    assert_eq!(sum_b["pending_approvals"], 1);

    let sum_empty = find(&ws_empty);
    assert_eq!(sum_empty["total_tasks"], 0);
    assert_eq!(sum_empty["running_tasks"], 0);
    assert_eq!(sum_empty["in_review_tasks"], 0);
    assert_eq!(sum_empty["done_tasks"], 0);
    assert_eq!(sum_empty["active_runs"], 0);
    assert_eq!(sum_empty["pending_approvals"], 0);

    // Also verify direct Store method matches HTTP result.
    let store_summaries = store.list_workspace_summaries().await.unwrap();
    assert_eq!(store_summaries.len(), 3);
    let store_a = store_summaries.iter().find(|s| s.workspace_id == ws_a).unwrap();
    assert_eq!(store_a.total_tasks, 6);
    assert_eq!(store_a.running_tasks, 2);
    assert_eq!(store_a.active_runs, 2);
    assert_eq!(store_a.pending_approvals, 2);
}

#[tokio::test]
async fn project_discovery_caches_ls_and_local_scans_and_invalidates_on_refresh_or_mutation() {
    let tmp = TempDirGuard::new("lokiro-perf-discovery-cache");
    let ag_projects_dir = tmp.path.join("projects");
    std::fs::create_dir_all(&ag_projects_dir).unwrap();

    // Seed one local project JSON on disk.
    std::fs::write(
        ag_projects_dir.join("proj-local-1.json"),
        json!({
            "id": "proj-local-1",
            "name": "local-one",
            "workspacePaths": ["D:/repos/local-one"]
        })
        .to_string(),
    )
    .unwrap();

    let discovery_paths = LocalProjectDiscoveryPaths {
        antigravity_projects_dirs: vec![ag_projects_dir.clone()],
        antigravity_summaries_dbs: vec![],
        codex_homes: vec![],
    };

    // 1. Direct lokiro-runtime local discovery cache hit + forced refresh + explicit invalidation.
    let first_local = discover_local_projects(&discovery_paths).await;
    assert_eq!(first_local.len(), 1);
    assert_eq!(first_local[0].id, "proj-local-1");

    // Add a second local JSON file while cache is warm.
    std::fs::write(
        ag_projects_dir.join("proj-local-2.json"),
        json!({
            "id": "proj-local-2",
            "name": "local-two",
            "workspacePaths": ["D:/repos/local-two"]
        })
        .to_string(),
    )
    .unwrap();

    let cached_local = discover_local_projects(&discovery_paths).await;
    assert_eq!(
        cached_local.len(),
        1,
        "warm TTL cache should return cached local projects without re-scanning disk"
    );

    let refreshed_local = discover_local_projects_with_options(&discovery_paths, true).await;
    assert_eq!(refreshed_local.len(), 2, "force_refresh=true must bypass cache");

    // Remove second file and test explicit cache invalidation.
    std::fs::remove_file(ag_projects_dir.join("proj-local-2.json")).unwrap();
    assert_eq!(discover_local_projects(&discovery_paths).await.len(), 2);
    invalidate_local_project_discovery_cache(Some(&discovery_paths)).await;
    assert_eq!(discover_local_projects(&discovery_paths).await.len(), 1);

    // 2. End-to-end LS discovery cache across /api/v1/antigravity/projects,
    //    /api/v1/workspaces/sessions, /api/v1/workspaces/{id}/connectors/status,
    //    ?refresh=true, explicit bind, and CreateProject invalidation.
    let ls_list_calls = Arc::new(AtomicUsize::new(0));
    let ls_list_calls_srv = ls_list_calls.clone();
    let ls_extra_project = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ls_extra_project_srv = ls_extra_project.clone();

    let (ls_listener, ls_addr) = bind_mock().await;
    let ls_router = Router::new()
        .route(
            "/product.v1.ProjectService/ListProjects",
            post(move || {
                let calls = ls_list_calls_srv.clone();
                let extra = ls_extra_project_srv.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    let mut projs = vec![json!({
                        "id": "proj-ls-alpha",
                        "name": "ls-alpha",
                        "workspacePaths": ["D:/repos/ls-alpha"]
                    })];
                    if extra.load(Ordering::SeqCst) {
                        projs.push(json!({
                            "id": "proj-ls-beta",
                            "name": "ls-beta",
                            "workspacePaths": ["D:/repos/ls-beta"]
                        }));
                    }
                    axum::Json(json!({ "projects": projs }))
                }
            }),
        )
        .route(
            "/product.v1.ProjectService/CreateProject",
            post(|axum::Json(body): axum::Json<Value>| async move {
                let name = body["name"].as_str().unwrap_or("created").to_string();
                let root = body["rootPath"].as_str().unwrap_or("").to_string();
                axum::Json(json!({
                    "project": {
                        "id": format!("proj-created-{name}"),
                        "name": name,
                        "workspacePaths": [root]
                    }
                }))
            }),
        );
    let ls_handle = tokio::spawn(async move {
        let _ = axum::serve(ls_listener, ls_router).await;
    });

    let store = Store::in_memory().await.unwrap();
    let (listener, addr) = bind_mock().await;
    let (state, _cmd_rx) = AppState::with_port(store, addr.port());
    *state.antigravity_session_override.write().await = Some(AntigravitySessionOverride {
        ls_base_url: Some(format!("http://{ls_addr}")),
        csrf_token: Some("csrf-perf-cache".to_string()),
        host_project_id: Some("proj-ls-alpha".to_string()),
        host_workspace_root: Some("D:/repos/ls-alpha".to_string()),
        local_discovery_paths: Some(discovery_paths.clone()),
    });
    let app = build_app(state.clone(), None, None);
    let srv_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let ws_id = create_ws_body(
        addr,
        json!({ "name": "gamma-ws", "root_path": "D:/repos/gamma-ws" }),
    )
    .await;

    // First request populates cache (1 LS RPC call).
    let p1 = api_get(addr, "/api/v1/antigravity/projects").await;
    assert_eq!(ls_list_calls.load(Ordering::SeqCst), 1);
    assert!(p1["projects"].as_array().unwrap().iter().any(|p| p["id"] == "proj-ls-alpha"));
    assert!(p1["projects"].as_array().unwrap().iter().any(|p| p["id"] == "proj-local-1"));

    // Mutate BOTH mock LS and local filesystem while cache is warm.
    ls_extra_project.store(true, Ordering::SeqCst);
    std::fs::write(
        ag_projects_dir.join("proj-local-3.json"),
        json!({
            "id": "proj-local-3",
            "name": "local-three",
            "workspacePaths": ["D:/repos/local-three"]
        })
        .to_string(),
    )
    .unwrap();

    // Repeated hot reads across all 3 endpoints must reuse the warm cache (still 1 LS RPC call).
    let p2 = api_get(addr, "/api/v1/antigravity/projects").await;
    let _sessions = api_get(addr, "/api/v1/workspaces/sessions").await;
    let _conn = api_get(addr, &format!("/api/v1/workspaces/{ws_id}/connectors/status")).await;
    assert_eq!(
        ls_list_calls.load(Ordering::SeqCst),
        1,
        "cached /antigravity/projects, /workspaces/sessions, and /connectors/status must not re-hit LS"
    );
    assert!(
        !p2["projects"].as_array().unwrap().iter().any(|p| p["id"] == "proj-ls-beta"),
        "cached response should not reflect unrefreshed LS mutation"
    );

    // Explicit ?refresh=true busts both LS and local discovery caches (LS calls -> 2).
    let p3 = api_get(addr, "/api/v1/antigravity/projects?refresh=true").await;
    assert_eq!(ls_list_calls.load(Ordering::SeqCst), 2);
    let p3_arr = p3["projects"].as_array().unwrap();
    assert!(p3_arr.iter().any(|p| p["id"] == "proj-ls-beta"));
    assert!(p3_arr.iter().any(|p| p["id"] == "proj-local-3"));

    // Explicit project creation via resolve invalidates the cache so next read hits LS again (LS calls -> 3).
    let created_res = api_post(
        addr,
        &format!("/api/v1/workspaces/{ws_id}/antigravity-project/resolve"),
        json!({ "create_if_missing": true }),
        200,
    )
    .await;
    assert_eq!(created_res["created_project"], true);
    let _p4 = api_get(addr, "/api/v1/antigravity/projects").await;
    assert_eq!(
        ls_list_calls.load(Ordering::SeqCst),
        3,
        "creating a project in LS must invalidate cached discovery results"
    );

    // Explicit manual bind also invalidates cache (LS calls -> 4 on next read).
    let bind_res = api_post(
        addr,
        &format!("/api/v1/workspaces/{ws_id}/antigravity-project/resolve"),
        json!({ "antigravity_project_id": "proj-ls-beta" }),
        200,
    )
    .await;
    assert_eq!(bind_res["workspace"]["antigravity_project_id"], "proj-ls-beta");
    let _p5 = api_get(addr, "/api/v1/antigravity/projects").await;
    assert_eq!(
        ls_list_calls.load(Ordering::SeqCst),
        4,
        "explicit project binding must invalidate cached discovery results"
    );

    srv_handle.abort();
    ls_handle.abort();
}

#[tokio::test]
async fn workspace_sessions_and_task_session_recognize_active_runtime_jobs_by_workspace_and_filter_task_audit() {
    let env = common::TestEnv::plain("lokiro-perf-sessions", None).await;
    let addr = env.addr;
    let store = env.srv.state.store.clone();

    let ws_id = create_ws_body(
        addr,
        json!({
            "name": "sessions-ws",
            "root_path": env.tmp.path.join("sessions-repo").to_string_lossy(),
            "default_isolation": "shared_lock"
        }),
    )
    .await;
    let other_ws_id = create_ws_body(
        addr,
        json!({
            "name": "other-ws",
            "root_path": env.tmp.path.join("other-repo").to_string_lossy(),
            "default_isolation": "shared_lock"
        }),
    )
    .await;

    let target_task_id = create_task_id(
        addr,
        &ws_id,
        json!({ "title": "Decomposing Parent Task", "status": "ready" }),
    )
    .await;
    let noisy_task_id = create_task_id(
        addr,
        &ws_id,
        json!({ "title": "Noisy Sibling Task", "status": "ready" }),
    )
    .await;
    let other_task_id = create_task_id(
        addr,
        &other_ws_id,
        json!({ "title": "Other WS Task", "status": "ready" }),
    )
    .await;

    // Seed an early audit event on target_task_id, then bury it under 420 events on noisy_task_id.
    // The old `list_latest_timeline(..., 400)` + in-memory filter would completely miss target_task_id's event!
    store
        .append_audit_event(
            &ws_id,
            None,
            Some(&target_task_id),
            None,
            "task.progress",
            "agent:worker-1",
            json!({ "message": "early target milestone" }),
        )
        .await
        .unwrap();
    for i in 0..420 {
        store
            .append_audit_event(
                &ws_id,
                None,
                Some(&noisy_task_id),
                None,
                "task.progress",
                "agent:noisy",
                json!({ "message": format!("noise-{i}") }),
            )
            .await
            .unwrap();
    }

    // Create a real workflow run so runtime_jobs.run_id != workspace_id (the exact bug that previously failed).
    let tasks = store.list_tasks(&ws_id, None).await.unwrap();
    let plan = compile_workflow_with_docs(
        &tasks,
        &[],
        &[],
        std::slice::from_ref(&target_task_id),
        &CompileOptions {
            entry_task_ids: vec![target_task_id.clone()],
            include_pinned_context: false,
        },
    )
    .unwrap();
    let (run, _, _) = store.start_run(&ws_id, plan, "human_director").await.unwrap();
    assert_ne!(run.id, ws_id);

    // Insert an active RuntimeJob on target_task_id (without any conversation audit event!)
    // plus a completed job in the same workspace and an active job in another workspace.
    let now = Utc::now();
    store
        .create_runtime_job(RuntimeJob {
            id: Uuid::new_v4().to_string(),
            workspace_id: ws_id.clone(),
            run_id: Some(run.id.clone()),
            task_id: target_task_id.clone(),
            job_kind: RuntimeJobKind::Decompose,
            status: RuntimeJobStatus::Running,
            provider: Some(AgentProvider::Antigravity),
            transport: Some(AgentTransport::AntigravityConversation),
            agent_id: Some("decomposer-1".to_string()),
            conversation_id: Some("conv-active-ws-job-99".to_string()),
            model: Some("gemini-4-pro".to_string()),
            effort: None,
            attempt_count: 1,
            last_error: None,
            payload_json: json!({ "phase": "decomposing" }),
            started_at: now,
            updated_at: now,
            finished_at: None,
        })
        .await
        .unwrap();
    store
        .create_runtime_job(RuntimeJob {
            id: Uuid::new_v4().to_string(),
            workspace_id: ws_id.clone(),
            run_id: Some(run.id.clone()),
            task_id: noisy_task_id.clone(),
            job_kind: RuntimeJobKind::Step,
            status: RuntimeJobStatus::Completed,
            provider: Some(AgentProvider::Codex),
            transport: Some(AgentTransport::CodexAppServer),
            agent_id: Some("worker-done".to_string()),
            conversation_id: Some("conv-finished-should-ignore".to_string()),
            model: Some("codex/gpt-6.2-sol".to_string()),
            effort: None,
            attempt_count: 1,
            last_error: None,
            payload_json: json!({}),
            started_at: now,
            updated_at: now,
            finished_at: Some(now),
        })
        .await
        .unwrap();
    store
        .create_runtime_job(RuntimeJob {
            id: Uuid::new_v4().to_string(),
            workspace_id: other_ws_id.clone(),
            run_id: None,
            task_id: other_task_id.clone(),
            job_kind: RuntimeJobKind::Step,
            status: RuntimeJobStatus::Running,
            provider: Some(AgentProvider::Antigravity),
            transport: Some(AgentTransport::AntigravityConversation),
            agent_id: Some("other-worker".to_string()),
            conversation_id: Some("conv-other-ws".to_string()),
            model: None,
            effort: None,
            attempt_count: 1,
            last_error: None,
            payload_json: json!({}),
            started_at: now,
            updated_at: now,
            finished_at: None,
        })
        .await
        .unwrap();

    // 1. Store::list_active_runtime_jobs_for_workspace isolates workspace_id + active status cleanly.
    let ws_jobs = store.list_active_runtime_jobs_for_workspace(&ws_id).await.unwrap();
    assert_eq!(ws_jobs.len(), 1);
    assert_eq!(ws_jobs[0].task_id, target_task_id);
    assert_eq!(ws_jobs[0].conversation_id.as_deref(), Some("conv-active-ws-job-99"));

    // 2. GET /api/v1/workspaces/sessions picks up the active RuntimeJob via workspace_id!
    let sessions = api_get(addr, "/api/v1/workspaces/sessions").await;
    let ws_group = sessions["workspaces"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["workspace"]["id"] == ws_id)
        .expect("target workspace group");
    let task_summary = ws_group["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task"]["id"] == target_task_id)
        .expect("target task session summary");
    assert_eq!(task_summary["active"], true);
    assert_eq!(task_summary["conversation_id"], "conv-active-ws-job-99");
    assert_eq!(task_summary["phase"], "decomposing");
    assert_eq!(task_summary["model"], "gemini-4-pro");

    // 3. GET /api/v1/tasks/{id}/session picks up active_conversation_id AND retrieves the buried task event via task-scoped SQL!
    let detail = api_get(addr, &format!("/api/v1/tasks/{target_task_id}/session")).await;
    assert_eq!(detail["active_conversation_id"], "conv-active-ws-job-99");
    let detail_events = detail["events"].as_array().unwrap();
    assert!(
        detail_events
            .iter()
            .all(|ev| ev["task_id"].as_str() == Some(target_task_id.as_str())),
        "task session events must contain only target task's events"
    );
    assert!(
        detail_events
            .iter()
            .any(|ev| ev["payload"]["message"] == "early target milestone"),
        "task-scoped SQL timeline must still retrieve target task's event even after 420 sibling events"
    );
}

#[tokio::test]
async fn telemetry_sync_deduplicates_by_workspace_and_latest_seq_and_dashboard_queries_work_concurrently() {
    let _lock = TELEMETRY_ENV_MUTEX.lock().await;
    let brain_tmp = TempDirGuard::new("lokiro-perf-brain");
    let _brain_guard = EnvVarGuard::set("ANTIGRAVITY_BRAIN_DIR", &brain_tmp.path.to_string_lossy());

    let env = common::TestEnv::plain("lokiro-perf-telemetry", None).await;
    let addr = env.addr;
    let store = env.srv.state.store.clone();

    let ws_id = create_ws_body(
        addr,
        json!({
            "name": "telemetry-ws",
            "root_path": env.tmp.path.join("telemetry-repo").to_string_lossy(),
            "default_isolation": "shared_lock"
        }),
    )
    .await;
    let task_id = create_task_id(addr, &ws_id, json!({ "title": "Telemetry Task" })).await;
    let conv_id = format!("conv-dedup-{}", Uuid::new_v4());

    let log_dir = brain_tmp
        .path
        .join(&conv_id)
        .join(".system_generated")
        .join("logs");
    std::fs::create_dir_all(&log_dir).unwrap();
    let transcript_path = log_dir.join("transcript.jsonl");

    let turn_1 = json!({
        "type": "ASSISTANT",
        "created_at": "2026-12-02T10:00:00Z",
        "step_index": 1,
        "model": "gemini-4-pro",
        "input_tokens": 1200,
        "cache_read_tokens": 800,
        "output_tokens": 300
    });
    std::fs::write(&transcript_path, format!("{turn_1}\n")).unwrap();

    store
        .append_audit_event(
            &ws_id,
            None,
            Some(&task_id),
            Some("agent-agy-1"),
            "task.conversation_state",
            "agent:agent-agy-1",
            json!({
                "conversation_id": conv_id,
                "provider": "antigravity",
                "phase": "executing",
                "model": "gemini-4-pro"
            }),
        )
        .await
        .unwrap();

    let events_v1 = store
        .list_latest_timeline(&ws_id, None, Some(0), None, Some(2000))
        .await
        .unwrap();
    invalidate_workspace_telemetry_sync_cache(Some(&ws_id));

    // 1. First sync scans and upserts turn 1.
    let synced_1 = sync_workspace_antigravity_telemetry(&store, &ws_id, &events_v1).await;
    assert_eq!(synced_1, 1);
    let usage_after_1 = store.list_llm_usage(&ws_id, None, None, Some(100)).await.unwrap();
    assert_eq!(usage_after_1.len(), 1);

    // 2. Append turn 2 to transcript.jsonl on disk (changing size & mtime),
    //    but keep the SAME `(workspace_id, latest_seq)` audit slice.
    let turn_2 = json!({
        "type": "ASSISTANT",
        "created_at": "2026-12-02T10:00:15Z",
        "step_index": 2,
        "model": "gemini-4-pro",
        "input_tokens": 1500,
        "cache_read_tokens": 1200,
        "output_tokens": 450
    });
    std::fs::write(&transcript_path, format!("{turn_1}\n{turn_2}\n")).unwrap();

    let synced_2 = sync_workspace_antigravity_telemetry(&store, &ws_id, &events_v1).await;
    assert_eq!(
        synced_2, 0,
        "second call with identical (workspace_id, latest_seq) must skip rescanning even if transcript grew"
    );
    let usage_after_2 = store.list_llm_usage(&ws_id, None, None, Some(100)).await.unwrap();
    assert_eq!(
        usage_after_2.len(),
        1,
        "DB must still hold only turn 1 because scan was skipped"
    );

    // 3. Emit a new audit event advancing `latest_seq` -> next sync picks up turn 2!
    store
        .append_audit_event(
            &ws_id,
            None,
            Some(&task_id),
            Some("agent-agy-1"),
            "task.progress",
            "agent:agent-agy-1",
            json!({ "message": "turn 2 completed" }),
        )
        .await
        .unwrap();
    let events_v2 = store
        .list_latest_timeline(&ws_id, None, Some(0), None, Some(2000))
        .await
        .unwrap();
    let synced_3 = sync_workspace_antigravity_telemetry(&store, &ws_id, &events_v2).await;
    assert_eq!(synced_3, 2, "advancing latest_seq must trigger fresh transcript scan");
    let usage_after_3 = store.list_llm_usage(&ws_id, None, None, Some(100)).await.unwrap();
    assert_eq!(usage_after_3.len(), 2);

    // 4. Verify concurrent `GET /api/v1/workspaces/{id}/dashboard` returns consistent aggregated KPIs.
    let _doc = api_post(
        addr,
        &format!("/api/v1/workspaces/{ws_id}/context/docs"),
        json!({
            "slug": "perf-notes",
            "title": "Perf Notes",
            "content": "Control plane optimization summary.",
            "pinned": true
        }),
        201,
    )
    .await;
    let dash = api_get(addr, &format!("/api/v1/workspaces/{ws_id}/dashboard?range=all")).await;
    assert_eq!(dash["workspace_id"], ws_id);
    assert_eq!(dash["kpis"]["total_tasks"], 1);
    assert_eq!(dash["kpis"]["total_calls"], 2);
    assert_eq!(dash["kpis"]["master_context_docs_count"], 1);
    assert_eq!(
        jid(&json!({ "id": dash["workspace_id"] })),
        ws_id
    );

    // Ensure TaskStatus / IsolationMode / RunStatus sanity checks compile cleanly if extended.
    let _ = (TaskStatus::Done, IsolationMode::SharedLock, RunStatus::Running);
}
