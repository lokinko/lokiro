use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};

use lokiro_server::app::build_app;
use lokiro_server::state::{AntigravitySessionOverride, AppState};
use lokiro_store::Store;

mod common;
use common::{
    TempDirGuard, api_del, api_get, api_patch, api_post, bind_mock, create_ws_body, http_request,
    jid, spawn_test_server,
};

#[tokio::test]
async fn todo_workspace_binding_crud_by_path_and_filters() {
    let tmp = TempDirGuard::new("lokiro-todo-ws-api");
    let srv = spawn_test_server(&tmp.path.join("lokiro.db"), None).await;
    let addr = srv.addr;

    // 1. Create unbound todo (workspace_id: null).
    let unbound_res = api_post(
        addr,
        "/api/v1/todos",
        json!({
            "title": "Triage weekly alerts",
            "description": "Review minor alerts across repos",
            "workspace_id": null
        }),
        201,
    )
    .await;
    let unbound_id = jid(&unbound_res["item"]);
    assert_eq!(unbound_res["workspace_created"], false);
    assert_eq!(unbound_res["item"]["status"], "pending");
    assert_eq!(unbound_res["item"]["priority"], "p2");
    assert_eq!(unbound_res["item"]["source"], "manual");
    assert!(unbound_res["item"]["workspace_id"].is_null());
    assert!(unbound_res["workspace_binding"].is_null());

    // 2. Create todo by working_path -> auto-creates workspace & binds it.
    let alpha_path = tmp.path.join("alpha-repo");
    std::fs::create_dir_all(&alpha_path).unwrap();
    let alpha_raw = format!("{}\\", alpha_path.to_string_lossy());

    let by_path_1 = api_post(
        addr,
        "/api/v1/todos",
        json!({
            "title": "Audit alpha migrations",
            "priority": "p0",
            "source": "webhook",
            "working_path": alpha_raw,
            "workspace_name": "Alpha Repo",
            "default_isolation": "git_worktree",
            "default_run_mode": "turbo",
            "antigravity_project_id": "outside-of-project"
        }),
        201,
    )
    .await;
    let todo_alpha_1 = jid(&by_path_1["item"]);
    assert_eq!(by_path_1["workspace_created"], true);
    let ws_alpha_id = by_path_1["item"]["workspace_id"]
        .as_str()
        .expect("workspace_id")
        .to_string();
    assert_eq!(by_path_1["workspace_binding"]["workspace_id"], ws_alpha_id);
    assert_eq!(by_path_1["workspace_binding"]["workspace_name"], "Alpha Repo");
    assert_eq!(
        by_path_1["workspace_binding"]["antigravity_project_id"],
        "outside-of-project"
    );
    assert_eq!(
        by_path_1["workspace_binding"]["project_binding_status"],
        "bound"
    );

    // 3. Create second todo with equivalent working_path -> idempotently reuses existing workspace!
    let alpha_alt = alpha_path.to_string_lossy().replace('\\', "/");
    let by_path_2 = api_post(
        addr,
        "/api/v1/todos",
        json!({
            "title": "Check alpha deps",
            "priority": "p1",
            "status": "queued",
            "working_path": alpha_alt
        }),
        201,
    )
    .await;
    let todo_alpha_2 = jid(&by_path_2["item"]);
    assert_eq!(by_path_2["workspace_created"], false);
    assert_eq!(by_path_2["item"]["workspace_id"], ws_alpha_id);

    // 4. POST /api/v1/workspaces/{id}/todos automatically binds to path workspace.
    let ws_beta_id = create_ws_body(
        addr,
        json!({
            "name": "Beta Repo",
            "root_path": tmp.path.join("beta-repo").to_string_lossy()
        }),
    )
    .await;

    let beta_todo_res = api_post(
        addr,
        &format!("/api/v1/workspaces/{ws_beta_id}/todos"),
        json!({
            "title": "Run beta smoke tests",
            "priority": "p1"
        }),
        201,
    )
    .await;
    let todo_beta = jid(&beta_todo_res["item"]);
    assert_eq!(beta_todo_res["item"]["workspace_id"], ws_beta_id);
    assert_eq!(beta_todo_res["workspace_binding"]["workspace_id"], ws_beta_id);
    assert_eq!(beta_todo_res["workspace_binding"]["workspace_name"], "Beta Repo");

    // Reject conflicting workspace_id on workspace-scoped create.
    let conflict_resp = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_beta_id}/todos"),
        Some(json!({ "title": "Mismatch", "workspace_id": ws_alpha_id })),
    )
    .await;
    assert_eq!(conflict_resp.status, 400);

    // 5. Cross-workspace filtering: all, workspace_id, unbound_only, status, workspace-scoped GET.
    let all = api_get(addr, "/api/v1/todos").await;
    assert_eq!(all.as_array().unwrap().len(), 4);

    let alpha_list = api_get(addr, &format!("/api/v1/todos?workspace_id={ws_alpha_id}")).await;
    let alpha_arr = alpha_list.as_array().unwrap();
    assert_eq!(alpha_arr.len(), 2);
    assert_eq!(alpha_arr[0]["item"]["id"], todo_alpha_1);
    assert_eq!(alpha_arr[1]["item"]["id"], todo_alpha_2);

    let alpha_queued = api_get(
        addr,
        &format!("/api/v1/workspaces/{ws_alpha_id}/todos?status=queued"),
    )
    .await;
    assert_eq!(alpha_queued.as_array().unwrap().len(), 1);
    assert_eq!(alpha_queued[0]["item"]["id"], todo_alpha_2);

    let unbound_only = api_get(addr, "/api/v1/todos?unbound_only=true").await;
    assert_eq!(unbound_only.as_array().unwrap().len(), 1);
    assert_eq!(unbound_only[0]["item"]["id"], unbound_id);

    let bad_query = http_request(
        addr,
        "GET",
        &format!("/api/v1/todos?workspace_id={ws_alpha_id}&unbound_only=true"),
        None,
    )
    .await;
    assert_eq!(bad_query.status, 400);

    // 6. POST /api/v1/todos/{todo_id}/bind-workspace: bind via working_path (creates), rebind by id, unbind via null.
    let gamma_path = tmp.path.join("gamma-repo");
    std::fs::create_dir_all(&gamma_path).unwrap();

    let bind_gamma = api_post(
        addr,
        &format!("/api/v1/todos/{unbound_id}/bind-workspace"),
        json!({
            "working_path": gamma_path.to_string_lossy(),
            "workspace_name": "Gamma Repo"
        }),
        200,
    )
    .await;
    assert_eq!(bind_gamma["workspace_created"], true);
    let ws_gamma_id = bind_gamma["item"]["workspace_id"].as_str().unwrap().to_string();
    assert_eq!(bind_gamma["workspace_binding"]["workspace_id"], ws_gamma_id);
    assert_eq!(bind_gamma["workspace_binding"]["workspace_name"], "Gamma Repo");

    // Rebind by existing workspace_id -> workspace_created = false.
    let rebind_beta = api_post(
        addr,
        &format!("/api/v1/todos/{unbound_id}/bind-workspace"),
        json!({ "workspace_id": ws_beta_id }),
        200,
    )
    .await;
    assert_eq!(rebind_beta["workspace_created"], false);
    assert_eq!(rebind_beta["item"]["workspace_id"], ws_beta_id);
    assert_eq!(rebind_beta["workspace_binding"]["workspace_name"], "Beta Repo");

    // Unbind via workspace_id: null.
    let unbind_res = api_post(
        addr,
        &format!("/api/v1/todos/{unbound_id}/bind-workspace"),
        json!({ "workspace_id": null }),
        200,
    )
    .await;
    assert_eq!(unbind_res["workspace_created"], false);
    assert!(unbind_res["item"]["workspace_id"].is_null());
    assert!(unbind_res["workspace_binding"].is_null());

    // Empty body or dual workspace_id + working_path returns 400; missing todo returns 404 without creating workspace.
    assert_eq!(
        http_request(
            addr,
            "POST",
            &format!("/api/v1/todos/{unbound_id}/bind-workspace"),
            Some(json!({})),
        )
        .await
        .status,
        400
    );
    assert_eq!(
        http_request(
            addr,
            "POST",
            &format!("/api/v1/todos/{unbound_id}/bind-workspace"),
            Some(json!({ "workspace_id": ws_beta_id, "working_path": gamma_path.to_string_lossy() })),
        )
        .await
        .status,
        400
    );
    let ws_count_before = api_get(addr, "/api/v1/workspaces").await.as_array().unwrap().len();
    assert_eq!(
        http_request(
            addr,
            "POST",
            "/api/v1/todos/nonexistent-todo/bind-workspace",
            Some(json!({ "working_path": tmp.path.join("never-created").to_string_lossy() })),
        )
        .await
        .status,
        404
    );
    let ws_count_after = api_get(addr, "/api/v1/workspaces").await.as_array().unwrap().len();
    assert_eq!(ws_count_before, ws_count_after);

    // 7. GET, PATCH (including workspace_id rebind & unbind), and DELETE.
    let patched = api_patch(
        addr,
        &format!("/api/v1/todos/{todo_beta}"),
        json!({
            "title": "Run beta full tests",
            "status": "completed",
            "priority": "p0",
            "result_summary": "All 42 checks passed",
            "result_payload": { "passed": 42 },
            "workspace_id": ws_alpha_id
        }),
        200,
    )
    .await;
    assert_eq!(patched["item"]["title"], "Run beta full tests");
    assert_eq!(patched["item"]["status"], "completed");
    assert!(patched["item"]["completed_at"].as_str().is_some());
    assert_eq!(patched["item"]["workspace_id"], ws_alpha_id);
    assert_eq!(patched["workspace_binding"]["workspace_name"], "Alpha Repo");

    let fetched = api_get(addr, &format!("/api/v1/todos/{todo_beta}")).await;
    assert_eq!(fetched["item"]["result_summary"], "All 42 checks passed");
    assert_eq!(fetched["item"]["workspace_id"], ws_alpha_id);

    // Deleting a workspace sets todo workspace_id to NULL, and GET /api/v1/todos?unbound_only=true returns it cleanly.
    srv.state.store.delete_workspace(&ws_alpha_id).await.unwrap();
    let after_ws_delete = api_get(addr, &format!("/api/v1/todos/{todo_beta}")).await;
    assert!(after_ws_delete["item"]["workspace_id"].is_null());
    assert!(after_ws_delete["workspace_binding"].is_null());

    // DELETE todo -> 204, subsequent GET -> 404.
    api_del(addr, &format!("/api/v1/todos/{todo_beta}"), 204).await;
    assert_eq!(
        http_request(addr, "GET", &format!("/api/v1/todos/{todo_beta}"), None)
            .await
            .status,
        404
    );
}

#[tokio::test]
async fn todo_endpoints_enrich_antigravity_workspace_binding_statuses() {
    // 1. Mock Antigravity Language Server exposing two known projects.
    let (ls_listener, ls_addr) = bind_mock().await;
    let ls_router = Router::new().route(
        "/product.v1.ProjectService/ListProjects",
        post(|| async {
            Json(json!({
                "projects": [
                    {
                        "id": "proj-host-lokiro",
                        "name": "lokiro",
                        "workspacePaths": ["D:/Users/Desktop/home/code/coding_space/lokiro"]
                    },
                    {
                        "id": "proj-other-beluga",
                        "name": "beluga",
                        "workspacePaths": ["D:/Users/Desktop/home/code/coding_space/beluga"]
                    }
                ]
            }))
        }),
    );
    let ls_handle = tokio::spawn(async move {
        let _ = axum::serve(ls_listener, ls_router).await;
    });

    // 2. Boot Lokiro server with isolated AntigravitySessionOverride.
    let store = Store::in_memory().await.unwrap();
    let (listener, addr) = bind_mock().await;
    let (state, _cmd_rx) = AppState::with_port(store, addr.port());
    *state.antigravity_session_override.write().await = Some(AntigravitySessionOverride {
        ls_base_url: Some(format!("http://{ls_addr}")),
        csrf_token: Some("csrf-todo-test".to_string()),
        host_project_id: Some("proj-host-lokiro".to_string()),
        host_workspace_root: Some(r"D:\Users\Desktop\home\code\coding_space\lokiro".to_string()),
        local_discovery_paths: None,
    });
    let app = build_app(state.clone(), None, None);
    let srv_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // 3. Create 3 workspaces representing host_matched, mismatch, and explicitly bound states.
    let ws_host_id = create_ws_body(
        addr,
        json!({
            "name": "lokiro",
            "root_path": r"D:\Users\Desktop\home\code\coding_space\lokiro"
        }),
    )
    .await;
    let ws_mismatch_id = create_ws_body(
        addr,
        json!({
            "name": "beluga",
            "root_path": r"D:\Users\Desktop\home\code\coding_space\beluga"
        }),
    )
    .await;
    let ws_bound_id = create_ws_body(
        addr,
        json!({
            "name": "beluga-bound",
            "root_path": r"D:\Users\Desktop\home\code\coding_space\beluga-bound",
            "antigravity_project_id": "outside-of-project"
        }),
    )
    .await;

    let t_host = jid(
        &api_post(
            addr,
            &format!("/api/v1/workspaces/{ws_host_id}/todos"),
            json!({ "title": "Host todo", "priority": "p0" }),
            201,
        )
        .await["item"],
    );
    let t_mismatch = jid(
        &api_post(
            addr,
            &format!("/api/v1/workspaces/{ws_mismatch_id}/todos"),
            json!({ "title": "Mismatch todo", "priority": "p1" }),
            201,
        )
        .await["item"],
    );
    let t_bound = jid(
        &api_post(
            addr,
            "/api/v1/todos",
            json!({ "title": "Bound todo", "workspace_id": ws_bound_id, "priority": "p2" }),
            201,
        )
        .await["item"],
    );
    let t_unbound = jid(
        &api_post(
            addr,
            "/api/v1/todos",
            json!({ "title": "Unbound todo", "priority": "p3" }),
            201,
        )
        .await["item"],
    );

    // 4. GET /api/v1/todos?refresh=true returns accurately enriched bindings for every item.
    let listed = api_get(addr, "/api/v1/todos?refresh=true").await;
    let arr = listed.as_array().unwrap();
    assert_eq!(arr.len(), 4);

    let find = |id: &str| -> &Value {
        arr.iter()
            .find(|entry| entry["item"]["id"] == id)
            .unwrap_or_else(|| panic!("missing todo {id} in {listed}"))
    };

    let host_entry = find(&t_host);
    assert_eq!(
        host_entry["workspace_binding"]["project_binding_status"],
        "host_matched"
    );
    assert!(host_entry["workspace_binding"]["project_binding_warning"].is_null());

    let mismatch_entry = find(&t_mismatch);
    assert_eq!(
        mismatch_entry["workspace_binding"]["project_binding_status"],
        "mismatch"
    );
    assert!(
        mismatch_entry["workspace_binding"]["project_binding_warning"]
            .as_str()
            .unwrap()
            .contains("beluga")
    );

    let bound_entry = find(&t_bound);
    assert_eq!(
        bound_entry["workspace_binding"]["project_binding_status"],
        "bound"
    );
    assert_eq!(
        bound_entry["workspace_binding"]["antigravity_project_id"],
        "outside-of-project"
    );

    let unbound_entry = find(&t_unbound);
    assert!(unbound_entry["workspace_binding"].is_null());

    // 5. Rebinding t_mismatch to ws_bound updates enriched status to "bound" immediately.
    let rebound = api_post(
        addr,
        &format!("/api/v1/todos/{t_mismatch}/bind-workspace"),
        json!({ "workspace_id": ws_bound_id, "refresh": true }),
        200,
    )
    .await;
    assert_eq!(rebound["workspace_created"], false);
    assert_eq!(
        rebound["workspace_binding"]["project_binding_status"],
        "bound"
    );
    assert!(rebound["workspace_binding"]["project_binding_warning"].is_null());

    srv_handle.abort();
    ls_handle.abort();
}

#[tokio::test]
async fn todo_api_filters_aliases_and_execute_persisted_todo_end_to_end() {
    let tmp = TempDirGuard::new("lokiro-todo-api-exec");
    let srv = spawn_test_server(&tmp.path.join("lokiro.db"), None).await;
    let addr = srv.addr;

    // 1. Create bound workspace with a pinned Master Context doc + shared_lock isolation.
    let alpha_dir = tmp.path.join("alpha-exec");
    std::fs::create_dir_all(&alpha_dir).unwrap();
    let ws_alpha_id = create_ws_body(
        addr,
        json!({
            "name": "Alpha Exec",
            "root_path": alpha_dir.to_string_lossy(),
            "default_isolation": "shared_lock"
        }),
    )
    .await;

    let _doc = api_post(
        addr,
        &format!("/api/v1/workspaces/{ws_alpha_id}/context/docs"),
        json!({
            "slug": "todo-exec-rules",
            "title": "To-Do Exec Rules",
            "content": "Pinned invariant for automated todo execution.",
            "pinned": true
        }),
        201,
    )
    .await;

    // 2. Create a bound todo with mock_write_file metadata and verify mutation response includes
    //    `workspace` and `normalized_root_path` alongside `item` and `workspace_binding`.
    let created_bound = api_post(
        addr,
        "/api/v1/todos",
        json!({
            "title": "Generate release health check",
            "description": "Verify workspace status and record artifact",
            "priority": "p0",
            "workspace_id": ws_alpha_id,
            "metadata": {
                "mock_write_file": {
                    "relative_path": "artifacts/persisted_exec.txt",
                    "content": "persisted-todo-executed"
                }
            }
        }),
        201,
    )
    .await;
    let bound_todo_id = jid(&created_bound["item"]);
    assert_eq!(created_bound["workspace"]["id"], ws_alpha_id);
    assert!(created_bound["normalized_root_path"].as_str().is_some());

    // 3. Create an unbound todo and test priority + q filters and frontend field aliases (`error_message`, `started_at`).
    let created_unbound = api_post(
        addr,
        "/api/v1/todos",
        json!({
            "title": "Global security digest",
            "description": "Summarize cross-repo advisories",
            "priority": "p2",
            "error_message": "initial-warning"
        }),
        201,
    )
    .await;
    let unbound_todo_id = jid(&created_unbound["item"]);
    assert_eq!(created_unbound["item"]["last_error"], "initial-warning");

    let p0_search = api_get(addr, "/api/v1/todos?priority=p0&q=release+health").await;
    assert_eq!(p0_search.as_array().unwrap().len(), 1);
    assert_eq!(p0_search[0]["item"]["id"], bound_todo_id);

    let ws_search = api_get(
        addr,
        &format!("/api/v1/workspaces/{ws_alpha_id}/todos?priority=p0&q=health"),
    )
    .await;
    assert_eq!(ws_search.as_array().unwrap().len(), 1);

    let aliased_patch = api_patch(
        addr,
        &format!("/api/v1/todos/{unbound_todo_id}"),
        json!({
            "error_message": null,
            "started_at": "2026-12-23T08:00:00Z"
        }),
        200,
    )
    .await;
    assert!(aliased_patch["item"]["last_error"].is_null());
    assert!(aliased_patch["item"]["executed_at"].as_str().is_some());

    // 4. Execute persisted bound todo via POST /api/v1/todos/{id}/execute -> completes, writes in
    //    bound workspace, injects pinned context, persists summary/payload, and emits audit events.
    let exec_bound = api_post(
        addr,
        &format!("/api/v1/todos/{bound_todo_id}/execute"),
        json!({ "use_mock": true }),
        200,
    )
    .await;
    assert_eq!(exec_bound["execution"]["succeeded"], true);
    assert_eq!(exec_bound["execution"]["workspace_id"], ws_alpha_id);
    assert_eq!(exec_bound["item"]["status"], "completed");
    assert!(exec_bound["item"]["result_summary"].as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(exec_bound["item"]["result_payload"]["succeeded"], true);
    assert_eq!(exec_bound["workspace"]["id"], ws_alpha_id);
    assert_eq!(
        exec_bound["execution"]["raw_output"]["todo_context"]["pinned_context_injected"],
        true
    );
    assert_eq!(
        std::fs::read_to_string(alpha_dir.join("artifacts/persisted_exec.txt")).unwrap(),
        "persisted-todo-executed"
    );

    // 5. Execute persisted unbound todo with `working_path` override -> auto-creates workspace,
    //    binds persisted todo in SQLite, and executes cleanly.
    let beta_dir = tmp.path.join("beta-auto-exec");
    std::fs::create_dir_all(&beta_dir).unwrap();
    let exec_by_path = api_post(
        addr,
        &format!("/api/v1/todos/{unbound_todo_id}/execute"),
        json!({
            "use_mock": true,
            "working_path": beta_dir.to_string_lossy(),
            "workspace_name": "Beta Auto Exec"
        }),
        200,
    )
    .await;
    assert_eq!(exec_by_path["execution"]["succeeded"], true);
    assert_eq!(exec_by_path["workspace_created"], true);
    let ws_beta_id = exec_by_path["item"]["workspace_id"].as_str().unwrap().to_string();
    assert_eq!(exec_by_path["workspace"]["id"], ws_beta_id);
    assert_eq!(exec_by_path["workspace_binding"]["workspace_name"], "Beta Auto Exec");
    assert_eq!(exec_by_path["item"]["status"], "completed");

    // 6. Execute truly unbound todo (no workspace) -> succeeds safely in isolated ReadOnly mode with zero FK errors.
    let pure_unbound = api_post(
        addr,
        "/api/v1/todos",
        json!({
            "title": "Read-only standalone reminder",
            "metadata": {
                "mock_write_file": {
                    "relative_path": "should_never_write.txt",
                    "content": "forbidden"
                }
            }
        }),
        201,
    )
    .await;
    let pure_unbound_id = jid(&pure_unbound["item"]);

    let exec_unbound = api_post(
        addr,
        &format!("/api/v1/todos/{pure_unbound_id}/execute"),
        json!({ "use_mock": true }),
        200,
    )
    .await;
    assert_eq!(exec_unbound["execution"]["succeeded"], true);
    assert!(exec_unbound["item"]["workspace_id"].is_null());
    assert!(exec_unbound["workspace_binding"].is_null());
    assert_eq!(exec_unbound["item"]["status"], "completed");
    assert_eq!(
        exec_unbound["execution"]["raw_output"]["todo_context"]["isolation_mode"],
        "read_only"
    );

    // 7. Invalid override (nonexistent workspace_id) returns 404 without corrupting todo status.
    let bad_exec = http_request(
        addr,
        "POST",
        &format!("/api/v1/todos/{pure_unbound_id}/execute"),
        Some(json!({ "use_mock": true, "workspace_id": "ws-missing-exec" })),
    )
    .await;
    assert_eq!(bad_exec.status, 404);
    let unchanged = api_get(addr, &format!("/api/v1/todos/{pure_unbound_id}")).await;
    assert_eq!(unchanged["item"]["status"], "completed");
}
