//! End-to-end integration tests for priority-tier scheduling (`P0`..`P3`),
//! concurrency-capped priority dispatch (`max_parallel_steps=1`), schedule REST CRUD & validation,
//! and the durable `run_due_schedules_tick` / `trigger_scheduled_task_now` engine.

use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use axum::Router;
use chrono::{TimeZone, Utc};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use lokiro_core::{AuditEvent, TaskStatus};
use lokiro_mcp::build_streamable_http_service_with_managers;
use lokiro_runtime::AntigravityConversationAdapter;
use lokiro_server::app::build_app;
use lokiro_server::orchestrator::{
    PriorityLevel, ScheduleLastStatus, run_due_schedules_tick, spawn_orchestrator,
};
use lokiro_server::state::{AppState, OrchestratorCommand};
use lokiro_store::{Store, TaskUpdatePatch};

mod common;
use common::{
    TempDirGuard, TestServer, api_del, api_get, api_patch, api_post, api_put, api_req,
    approve_all_pending, create_edge, create_task, create_task_id, create_ws, http_request, jid,
    resolve_approval, spawn_agy_mock, wait_approvals, wait_run, wait_run_status, wait_until,
};

async fn spawn_test_server_with_max_parallel(db_path: &Path, max_parallel_steps: usize) -> TestServer {
    let store = Store::connect_path(db_path).await.expect("connect sqlite store");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ephemeral port");
    let addr = listener.local_addr().unwrap();
    let (state, cmd_rx) = AppState::with_port(store, addr.port());
    let state = state.with_max_parallel_steps(max_parallel_steps);
    let orch_handle = spawn_orchestrator(state.clone(), cmd_rx);
    let mcp_service = build_streamable_http_service_with_managers(
        state.store.clone(),
        state.worktree_mgr.clone(),
        state.lease_mgr.clone(),
    );
    let app = build_app(state.clone(), Some(Router::new().nest_service("/mcp", mcp_service)), None);
    let srv_handle = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
    TestServer { addr, state, _orch_handle: orch_handle, _srv_handle: srv_handle }
}

async fn get_timeline(addr: SocketAddr, path: &str) -> Vec<AuditEvent> {
    let res = http_request(addr, "GET", path, None).await;
    assert_eq!(res.status, 200, "GET {path} failed: {}", res.text());
    serde_json::from_slice(&res.body).expect("valid AuditEvent list")
}

// =============================================================================
// (a) Priority-Level CRUD & Priority-Ordered Dispatch under max_parallel_steps=1
// =============================================================================

#[tokio::test]
async fn e2e_priority_levels_crud_and_strict_dispatch_order_under_concurrency_cap() {
    let tmp = TempDirGuard::new("lokiro-e2e-priority");
    let ws_dir = tmp.path.join("ws");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let srv = spawn_test_server_with_max_parallel(&tmp.path.join("lokiro.db"), 1).await;
    let addr = srv.addr;

    let ws_id = create_ws(addr, "priority-ws", &ws_dir, "shared_lock").await;

    // 1. Validate canonical priority_level mapping on create (P0=100, P1=70, P2=40, P3=10)
    //    and legacy compatibility when omitted (priority=0).
    let legacy = create_task(addr, &ws_id, json!({ "title": "Legacy Default" })).await;
    assert_eq!(legacy["priority"], 0);
    assert!(legacy["metadata"].get("priority_level").is_none());

    // Invalid priority_level rejected with 400
    let bad = api_req(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({ "title": "Bad Tier", "priority_level": "P9" })),
        400,
    )
    .await;
    assert_eq!(bad["code"], "VALIDATION_ERROR");

    // Create 4 agent tasks in scrambled order: P3, P1, P2, P0
    let t_p3 = create_task(
        addr,
        &ws_id,
        json!({
            "title": "Low Task P3",
            "status": "ready",
            "priority_level": "P3",
            "created_by_type": "agent",
            "isolation_mode": "shared_lock",
            "approval_policy": "none",
            "write_scope": ["src/p3.rs"],
            "metadata": { "custom_tag": "keep-me" }
        }),
    )
    .await;
    assert_eq!(t_p3["priority"], 10);
    assert_eq!(t_p3["metadata"]["priority_level"], "P3");
    assert_eq!(t_p3["metadata"]["custom_tag"], "keep-me");

    let t_p1 = create_task(
        addr,
        &ws_id,
        json!({
            "title": "High Task P1",
            "status": "ready",
            "priority_level": "P1",
            "created_by_type": "agent",
            "isolation_mode": "shared_lock",
            "approval_policy": "none",
            "write_scope": ["src/p1.rs"]
        }),
    )
    .await;
    assert_eq!(t_p1["priority"], 70);
    assert_eq!(t_p1["metadata"]["priority_level"], "P1");

    let t_p2 = create_task(
        addr,
        &ws_id,
        json!({
            "title": "Medium Task P2",
            "status": "ready",
            "priority_level": "P2",
            "created_by_type": "agent",
            "isolation_mode": "shared_lock",
            "approval_policy": "none",
            "write_scope": ["src/p2.rs"]
        }),
    )
    .await;
    assert_eq!(t_p2["priority"], 40);
    assert_eq!(t_p2["metadata"]["priority_level"], "P2");

    // Create originally as P3, then promote to P0 via PATCH preserving custom metadata
    let t_p0_initial = create_task(
        addr,
        &ws_id,
        json!({
            "title": "Urgent Task P0",
            "status": "ready",
            "priority_level": "P3",
            "created_by_type": "agent",
            "isolation_mode": "shared_lock",
            "approval_policy": "none",
            "write_scope": ["src/p0.rs"],
            "metadata": { "owner_team": "core" }
        }),
    )
    .await;
    let p0_id = jid(&t_p0_initial);
    let t_p0 = api_patch(
        addr,
        &format!("/api/v1/tasks/{p0_id}"),
        json!({ "priority_level": "P0" }),
        200,
    )
    .await;
    assert_eq!(t_p0["priority"], 100);
    assert_eq!(t_p0["metadata"]["priority_level"], "P0");
    assert_eq!(t_p0["metadata"]["owner_team"], "core", "PATCH priority_level must preserve unrelated metadata");

    // Verify numeric priority PATCH syncs metadata["priority_level"] bucket
    let legacy_id = jid(&legacy);
    let promoted_numeric = api_patch(
        addr,
        &format!("/api/v1/tasks/{legacy_id}"),
        json!({ "priority": 75 }),
        200,
    )
    .await;
    assert_eq!(promoted_numeric["priority"], 75);
    assert_eq!(promoted_numeric["metadata"]["priority_level"], "P1");

    // Verify CreateSubtaskRequest priority_level support & parent inheritance
    let parent_p0 = create_task_id(
        addr,
        &ws_id,
        json!({ "title": "Parent P0", "priority_level": "P0" }),
    )
    .await;
    let child_inherited = api_post(
        addr,
        &format!("/api/v1/tasks/{parent_p0}/subtasks"),
        json!({ "title": "Child Inherited" }),
        201,
    )
    .await;
    assert_eq!(child_inherited["task"]["priority"], 100);
    assert_eq!(child_inherited["task"]["metadata"]["priority_level"], "P0");

    let child_override = api_post(
        addr,
        &format!("/api/v1/tasks/{parent_p0}/subtasks"),
        json!({ "title": "Child Explicit P2", "priority_level": "P2" }),
        201,
    )
    .await;
    assert_eq!(child_override["task"]["priority"], 40);
    assert_eq!(child_override["task"]["metadata"]["priority_level"], "P2");

    // 2. Start a mock workflow run containing [P3, P1, P2, P0] with max_parallel_steps = 1
    let p3_id = jid(&t_p3);
    let p1_id = jid(&t_p1);
    let p2_id = jid(&t_p2);

    let start_res = api_post(
        addr,
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        json!({
            "entry_task_ids": [&p3_id, &p1_id, &p2_id, &p0_id],
            "include_pinned_context": false,
            "dispatch_mock_agents": true
        }),
        201,
    )
    .await;
    let run_id = jid(&start_res["run"]);

    // All 4 leaf tasks execute sequentially under max_parallel_steps=1 into in_review -> waiting_approval.
    wait_run_status(addr, &run_id, Duration::from_secs(20), "waiting_approval").await;
    approve_all_pending(addr, &ws_id, 4, "Approve priority-ordered leaf tasks").await;
    wait_run_status(addr, &run_id, Duration::from_secs(20), "completed").await;

    let timeline = get_timeline(addr, &format!("/api/v1/runs/{run_id}/timeline?limit=500")).await;
    let dispatched_order: Vec<String> = timeline
        .iter()
        .filter(|e| e.event_type == "orchestrator.step_dispatched")
        .filter_map(|e| e.task_id.clone())
        .collect();
    let claimed_order: Vec<String> = timeline
        .iter()
        .filter(|e| e.event_type == "task.claimed")
        .filter_map(|e| e.task_id.clone())
        .collect();

    assert_eq!(
        dispatched_order,
        vec![p0_id.clone(), p1_id.clone(), p2_id.clone(), p3_id.clone()],
        "mock_exec under max_parallel_steps=1 must strictly dispatch P0 -> P1 -> P2 -> P3"
    );
    assert_eq!(
        claimed_order,
        vec![p0_id, p1_id, p2_id, p3_id],
        "tasks under max_parallel_steps=1 must be claimed strictly in P0 -> P1 -> P2 -> P3 order"
    );
}

// =============================================================================
// (b) Schedule CRUD + Cron / Interval / Once Validation & Next-Run Preview
// =============================================================================

#[tokio::test]
async fn e2e_schedule_crud_and_validation_preview() {
    let tmp = TempDirGuard::new("lokiro-e2e-sched-crud");
    let ws_dir = tmp.path.join("ws");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let srv = spawn_test_server_with_max_parallel(&tmp.path.join("lokiro.db"), 4).await;
    let addr = srv.addr;

    let ws_id = create_ws(addr, "sched-crud-ws", &ws_dir, "shared_lock").await;

    // 1. POST /api/v1/schedules/validate — valid cron preview (5 timestamps)
    let from_ref = Utc.with_ymd_and_hms(2026, 6, 1, 10, 0, 0).unwrap();
    let cron_ok = api_post(
        addr,
        "/api/v1/schedules/validate",
        json!({
            "kind": "cron",
            "cron_expr": "*/15 10-12 * * 1-5",
            "timezone": "UTC",
            "from": from_ref.to_rfc3339()
        }),
        200,
    )
    .await;
    assert_eq!(cron_ok["valid"], true);
    assert_eq!(cron_ok["timezone"], "UTC");
    let next_runs = cron_ok["next_runs"].as_array().unwrap();
    assert_eq!(next_runs.len(), 5);
    assert_eq!(next_runs[0], "2026-06-01T10:15:00Z");
    assert_eq!(next_runs[1], "2026-06-01T10:30:00Z");
    assert_eq!(next_runs[2], "2026-06-01T10:45:00Z");
    assert_eq!(next_runs[3], "2026-06-01T11:00:00Z");
    assert_eq!(next_runs[4], "2026-06-01T11:15:00Z");

    // Valid interval preview (5 timestamps)
    let interval_ok = api_post(
        addr,
        "/api/v1/schedules/validate",
        json!({
            "kind": "interval",
            "interval_seconds": 60,
            "from": from_ref.to_rfc3339()
        }),
        200,
    )
    .await;
    assert_eq!(interval_ok["valid"], true);
    assert_eq!(interval_ok["next_runs"].as_array().unwrap().len(), 5);
    assert_eq!(interval_ok["next_runs"][0], "2026-06-01T10:01:00Z");
    assert_eq!(interval_ok["next_runs"][4], "2026-06-01T10:05:00Z");

    // Valid once preview (1 timestamp)
    let once_dt = Utc.with_ymd_and_hms(2026, 7, 4, 8, 30, 0).unwrap();
    let once_ok = api_post(
        addr,
        "/api/v1/schedules/validate",
        json!({ "kind": "once", "run_at": once_dt.to_rfc3339() }),
        200,
    )
    .await;
    assert_eq!(once_ok["valid"], true);
    assert_eq!(once_ok["next_runs"].as_array().unwrap().len(), 1);
    assert_eq!(once_ok["next_runs"][0], "2026-07-04T08:30:00Z");

    // Invalid interval (< 30s) & invalid cron expression
    let bad_interval = api_post(
        addr,
        "/api/v1/schedules/validate",
        json!({ "kind": "interval", "interval_seconds": 15 }),
        200,
    )
    .await;
    assert_eq!(bad_interval["valid"], false);
    assert!(bad_interval["error"].as_str().unwrap().contains("30"));

    let bad_cron = api_post(
        addr,
        "/api/v1/schedules/validate",
        json!({ "kind": "cron", "cron_expr": "*/0 * * * *" }),
        200,
    )
    .await;
    assert_eq!(bad_cron["valid"], false);
    assert!(bad_cron["error"].as_str().is_some());

    // Malformed RFC3339 date and overflow interval_seconds return 200 { valid: false, error } without panicking
    let bad_date = api_post(
        addr,
        "/api/v1/schedules/validate",
        json!({ "kind": "once", "run_at": "not-a-timestamp" }),
        200,
    )
    .await;
    assert_eq!(bad_date["valid"], false);
    assert!(bad_date["error"].as_str().unwrap().contains("RFC3339"));

    let huge_interval = api_post(
        addr,
        "/api/v1/schedules/validate",
        json!({ "kind": "interval", "interval_seconds": u64::MAX }),
        200,
    )
    .await;
    assert_eq!(huge_interval["valid"], false);
    assert!(huge_interval["error"].as_str().is_some());

    // 2. Schedule CRUD on tasks & sorted GET /api/v1/workspaces/{id}/schedules
    let t_low = create_task_id(
        addr,
        &ws_id,
        json!({ "title": "P3 Cron Job", "priority_level": "P3", "metadata": { "keep": 1 } }),
    )
    .await;
    let t_urgent = create_task_id(
        addr,
        &ws_id,
        json!({ "title": "P0 Interval Job", "priority_level": "P0" }),
    )
    .await;
    let t_med = create_task_id(
        addr,
        &ws_id,
        json!({ "title": "P2 Once Job", "priority_level": "P2" }),
    )
    .await;

    // Invalid PUT returns 400
    let bad_put = api_req(
        addr,
        "PUT",
        &format!("/api/v1/tasks/{t_low}/schedule"),
        Some(json!({ "enabled": true, "kind": "interval", "interval_seconds": 10 })),
        400,
    )
    .await;
    assert_eq!(bad_put["code"], "VALIDATION_ERROR");

    // Upsert schedules on all 3 tasks
    let s_low = api_put(
        addr,
        &format!("/api/v1/tasks/{t_low}/schedule"),
        json!({
            "enabled": true,
            "kind": "cron",
            "cron_expr": "*/5 * * * *",
            "timezone": "UTC",
            "run_mode": "default",
            "dispatch_mode": "mock"
        }),
        200,
    )
    .await;
    assert_eq!(s_low["priority_level"], "P3");
    assert_eq!(s_low["schedule"]["kind"], "cron");
    assert_eq!(s_low["schedule"]["timezone"], "UTC");
    assert!(s_low["schedule"]["next_run_at"].as_str().is_some());

    // Verify existing metadata preserved alongside schedule
    let t_low_after = api_get(addr, &format!("/api/v1/tasks/{t_low}")).await;
    assert_eq!(t_low_after["metadata"]["keep"], 1);
    assert_eq!(t_low_after["metadata"]["priority_level"], "P3");
    assert_eq!(t_low_after["metadata"]["schedule"]["kind"], "cron");

    let _s_urgent = api_put(
        addr,
        &format!("/api/v1/tasks/{t_urgent}/schedule"),
        json!({
            "enabled": true,
            "kind": "interval",
            "interval_seconds": 120,
            "run_mode": "turbo",
            "dispatch_mode": "mock"
        }),
        200,
    )
    .await;

    let _s_med = api_put(
        addr,
        &format!("/api/v1/tasks/{t_med}/schedule"),
        json!({
            "enabled": true,
            "kind": "once",
            "run_at": once_dt.to_rfc3339(),
            "dispatch_mode": "mock"
        }),
        200,
    )
    .await;

    // GET /api/v1/workspaces/{id}/schedules sorted priority DESC (P0 -> P2 -> P3)
    let list = api_get(addr, &format!("/api/v1/workspaces/{ws_id}/schedules")).await;
    let arr = list.as_array().unwrap();
    assert_eq!(arr.len(), 3);
    assert_eq!(arr[0]["task_id"], t_urgent);
    assert_eq!(arr[0]["priority_level"], "P0");
    assert_eq!(arr[1]["task_id"], t_med);
    assert_eq!(arr[1]["priority_level"], "P2");
    assert_eq!(arr[2]["task_id"], t_low);
    assert_eq!(arr[2]["priority_level"], "P3");

    // DELETE /api/v1/tasks/{task_id}/schedule removes schedule and emits task.schedule_updated
    api_del(addr, &format!("/api/v1/tasks/{t_med}/schedule"), 204).await;
    let list_after = api_get(addr, &format!("/api/v1/workspaces/{ws_id}/schedules")).await;
    assert_eq!(list_after.as_array().unwrap().len(), 2);

    let audit = get_timeline(addr, &format!("/api/v1/workspaces/{ws_id}/audit?limit=100")).await;
    let updated_events: Vec<&AuditEvent> = audit
        .iter()
        .filter(|e| e.event_type == "task.schedule_updated")
        .collect();
    assert!(updated_events.len() >= 4, "expected 3 upserts + 1 delete audit events");
    assert!(
        updated_events
            .iter()
            .any(|e| e.task_id.as_deref() == Some(t_med.as_str()) && e.payload["action"] == "deleted")
    );
}

// =============================================================================
// (c) run_due_schedules_tick: Priority Order, Once Auto-Disable, Interval/Cron
//     Advancement, Busy-Task Skip Guard, Manual Trigger, Failure & Audit Events
// =============================================================================

#[tokio::test]
async fn e2e_due_schedules_tick_priority_recurrence_busy_guard_and_manual_trigger() {
    let tmp = TempDirGuard::new("lokiro-e2e-sched-engine");
    let ws_dir = tmp.path.join("ws");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let srv = spawn_test_server_with_max_parallel(&tmp.path.join("lokiro.db"), 4).await;
    let addr = srv.addr;

    let ws_id = create_ws(addr, "sched-engine-ws", &ws_dir, "shared_lock").await;

    // Create 4 agent tasks with P3, P1, P2, P0 and distinct write scopes
    let mk_agent_task = |title: &str, tier: &str, scope: &str| {
        json!({
            "title": title,
            "status": "ready",
            "priority_level": tier,
            "created_by_type": "agent",
            "isolation_mode": "shared_lock",
            "approval_policy": "none",
            "write_scope": [scope]
        })
    };

    let t_p3_cron = create_task_id(addr, &ws_id, mk_agent_task("P3 Cron", "P3", "src/p3.rs")).await;
    let t_p1_interval = create_task_id(addr, &ws_id, mk_agent_task("P1 Interval", "P1", "src/p1.rs")).await;
    let t_p2_max2 = create_task_id(addr, &ws_id, mk_agent_task("P2 Max2", "P2", "src/p2.rs")).await;
    let t_p0_once = create_task_id(addr, &ws_id, mk_agent_task("P0 Once", "P0", "src/p0.rs")).await;
    let t_busy = create_task_id(addr, &ws_id, mk_agent_task("P0 Busy", "P0", "src/busy.rs")).await;
    let t_cancelled = create_task_id(
        addr,
        &ws_id,
        json!({
            "title": "Cancelled Scheduled Task",
            "status": "cancelled",
            "priority_level": "P3",
            "created_by_type": "agent",
            "isolation_mode": "shared_lock",
            "approval_policy": "none"
        }),
    )
    .await;

    // Set schedules that will all be due at `tick_now` (in the future so the 15s background reaper
    // never fires them prematurely during test setup!).
    let base_now = Utc::now();
    let once_due = base_now + chrono::Duration::hours(2);
    let tick_now = base_now + chrono::Duration::hours(3);

    // P0 Once (run_at = +2h, due at +3h, turbo run_mode)
    api_put(
        addr,
        &format!("/api/v1/tasks/{t_p0_once}/schedule"),
        json!({
            "enabled": true,
            "kind": "once",
            "run_at": once_due.to_rfc3339(),
            "run_mode": "turbo",
            "dispatch_mode": "mock"
        }),
        200,
    )
    .await;

    // P1 Interval (every 3600s -> next_run_at = ~base_now + 1h <= tick_now, never fires prematurely on 15s reaper)
    api_put(
        addr,
        &format!("/api/v1/tasks/{t_p1_interval}/schedule"),
        json!({
            "enabled": true,
            "kind": "interval",
            "interval_seconds": 3600,
            "dispatch_mode": "mock"
        }),
        200,
    )
    .await;

    // P2 Interval with max_runs = 2
    api_put(
        addr,
        &format!("/api/v1/tasks/{t_p2_max2}/schedule"),
        json!({
            "enabled": true,
            "kind": "interval",
            "interval_seconds": 3600,
            "max_runs": 2,
            "dispatch_mode": "mock"
        }),
        200,
    )
    .await;

    // P3 Cron (fires at top of hour ~1-2h ahead, guaranteed > Utc::now() + 59m and <= tick_now)
    let cron_hour = (base_now + chrono::Duration::hours(2)).format("%H").to_string().parse::<u32>().unwrap();
    api_put(
        addr,
        &format!("/api/v1/tasks/{t_p3_cron}/schedule"),
        json!({
            "enabled": true,
            "kind": "cron",
            "cron_expr": format!("0 {cron_hour} * * *"),
            "dispatch_mode": "mock"
        }),
        200,
    )
    .await;

    // Busy P0 task: mark Running before tick so busy guard skips it and advances next_run_at
    let busy_put = api_put(
        addr,
        &format!("/api/v1/tasks/{t_busy}/schedule"),
        json!({
            "enabled": true,
            "kind": "interval",
            "interval_seconds": 3600,
            "dispatch_mode": "mock"
        }),
        200,
    )
    .await;
    let busy_initial_next = busy_put["schedule"]["next_run_at"].as_str().unwrap().to_string();
    srv.state
        .store
        .update_task(
            &t_busy,
            TaskUpdatePatch {
                status: Some(TaskStatus::Running),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // Cancelled task with due once schedule -> must emit task.schedule_failed
    api_put(
        addr,
        &format!("/api/v1/tasks/{t_cancelled}/schedule"),
        json!({
            "enabled": true,
            "kind": "once",
            "run_at": once_due.to_rfc3339(),
            "dispatch_mode": "mock"
        }),
        200,
    )
    .await;

    // Execute Tick 1 at `tick_now`
    let report = run_due_schedules_tick(&srv.state, tick_now).await;
    assert_eq!(report.due_count, 6);
    assert_eq!(report.triggered, 4);
    assert_eq!(report.skipped_busy, 1);
    assert_eq!(report.failed, 1);

    // Verify strict priority firing order: P0 -> P1 -> P2 -> P3
    assert_eq!(
        report.triggered_task_ids,
        vec![t_p0_once.clone(), t_p1_interval.clone(), t_p2_max2.clone(), t_p3_cron.clone()],
        "due schedules must fire strictly in P0 -> P1 -> P2 -> P3 order"
    );
    assert_eq!(report.skipped_task_ids, vec![t_busy.clone()]);
    assert_eq!(report.failed_task_ids, vec![t_cancelled.clone()]);

    // Wait for triggered runs to progress:
    // - P0 Once uses `run_mode: "turbo"` so it auto-approves or completes cleanly.
    // - P1/P2/P3 use default `run_mode: "default"` so their single leaf enters `in_review` / `waiting_approval`.
    let p0_run_id = &report.triggered_run_ids[0];
    let p1_run_id = &report.triggered_run_ids[1];
    let p2_run_id = &report.triggered_run_ids[2];
    let p3_run_id = &report.triggered_run_ids[3];

    let p0_run = wait_run(addr, p0_run_id, Duration::from_secs(15), "p0 turbo run completed", |d| {
        let st = d["run"]["status"].as_str()?;
        (st == "completed").then(|| d.clone())
    })
    .await;
    assert_eq!(p0_run["run"]["run_mode"], "turbo");

    for default_run_id in [p1_run_id, p2_run_id, p3_run_id] {
        wait_run_status(addr, default_run_id, Duration::from_secs(15), "waiting_approval").await;
    }

    // While P2 Max2 is still in WaitingApproval (InReview), manual trigger must also be guarded with 409 Conflict!
    let p2_busy_manual = api_req(
        addr,
        "POST",
        &format!("/api/v1/tasks/{t_p2_max2}/schedule/trigger"),
        None,
        409,
    )
    .await;
    assert_eq!(p2_busy_manual["code"], "CONFLICT");

    // Approve pending leaf approvals for P1, P2, P3
    let default_run_ids = [p1_run_id.as_str(), p2_run_id.as_str(), p3_run_id.as_str()];
    let pending = wait_approvals(addr, &ws_id, Duration::from_secs(10), "pending leaf approvals", |arr| {
        let matching: Vec<Value> = arr
            .iter()
            .filter(|a| a["run_id"].as_str().is_some_and(|rid| default_run_ids.contains(&rid)))
            .cloned()
            .collect();
        (matching.len() == 3).then_some(matching)
    })
    .await;
    for appr in pending {
        resolve_approval(addr, appr["id"].as_str().unwrap(), "approved", "Confirm scheduled leaf").await;
    }
    for run_id in &report.triggered_run_ids {
        wait_run_status(addr, run_id, Duration::from_secs(15), "completed").await;
    }

    // Verify P0 Once auto-disabled with `completed`
    let p0_sched = api_get(addr, &format!("/api/v1/tasks/{t_p0_once}/schedule")).await;
    assert_eq!(p0_sched["schedule"]["enabled"], false);
    assert_eq!(p0_sched["schedule"]["last_status"], "completed");
    assert_eq!(p0_sched["schedule"]["run_count"], 1);
    assert!(p0_sched["schedule"].get("next_run_at").is_none() || p0_sched["schedule"]["next_run_at"].is_null());

    // Verify P1 Interval advanced next_run_at = tick_now + 3600s and stayed enabled
    let p1_sched = api_get(addr, &format!("/api/v1/tasks/{t_p1_interval}/schedule")).await;
    assert_eq!(p1_sched["schedule"]["enabled"], true);
    assert_eq!(p1_sched["schedule"]["last_status"], "triggered");
    assert_eq!(p1_sched["schedule"]["run_count"], 1);
    let p1_next: chrono::DateTime<Utc> = p1_sched["schedule"]["next_run_at"].as_str().unwrap().parse().unwrap();
    assert_eq!(p1_next, tick_now + chrono::Duration::seconds(3600));

    // Verify P3 Cron advanced strictly past tick_now
    let p3_sched = api_get(addr, &format!("/api/v1/tasks/{t_p3_cron}/schedule")).await;
    assert_eq!(p3_sched["schedule"]["enabled"], true);
    assert_eq!(p3_sched["schedule"]["last_status"], "triggered");
    assert_eq!(p3_sched["schedule"]["run_count"], 1);
    let p3_next: chrono::DateTime<Utc> = p3_sched["schedule"]["next_run_at"].as_str().unwrap().parse().unwrap();
    assert!(p3_next > tick_now, "cron next_run_at must advance strictly past tick_now");

    // Verify Busy task was skipped without launching a run, marked skipped_busy, and next_run_at advanced
    let busy_sched = api_get(addr, &format!("/api/v1/tasks/{t_busy}/schedule")).await;
    assert_eq!(busy_sched["schedule"]["last_status"], "skipped_busy");
    assert_eq!(busy_sched["schedule"]["run_count"], 0);
    assert!(busy_sched["schedule"].get("last_run_id").is_none());
    let busy_after_next = busy_sched["schedule"]["next_run_at"].as_str().unwrap();
    assert_ne!(busy_after_next, busy_initial_next, "recurring busy schedule must advance next_run_at");

    // Verify Cancelled task recorded failed status & error
    let fail_sched = api_get(addr, &format!("/api/v1/tasks/{t_cancelled}/schedule")).await;
    assert_eq!(fail_sched["schedule"]["last_status"], "failed");
    assert_eq!(fail_sched["schedule"]["enabled"], false);
    assert!(fail_sched["schedule"]["last_error"].as_str().unwrap().contains("cancelled"));

    // Verify audit events emitted for triggered (in P0->P1->P2->P3 order), skipped, and failed
    let audit = get_timeline(addr, &format!("/api/v1/workspaces/{ws_id}/audit?limit=500")).await;
    let triggered_audit_tasks: Vec<String> = audit
        .iter()
        .filter(|e| e.event_type == "task.schedule_triggered")
        .filter_map(|e| e.task_id.clone())
        .collect();
    assert_eq!(
        triggered_audit_tasks,
        vec![t_p0_once.clone(), t_p1_interval.clone(), t_p2_max2.clone(), t_p3_cron.clone()]
    );
    assert!(audit.iter().any(|e| e.event_type == "task.schedule_skipped" && e.task_id.as_deref() == Some(t_busy.as_str())));
    assert!(audit.iter().any(|e| e.event_type == "task.schedule_failed" && e.task_id.as_deref() == Some(t_cancelled.as_str())));

    // Manual trigger on busy task returns 409 Conflict
    let busy_manual = api_req(
        addr,
        "POST",
        &format!("/api/v1/tasks/{t_busy}/schedule/trigger"),
        None,
        409,
    )
    .await;
    assert_eq!(busy_manual["code"], "CONFLICT");

    // Manual trigger on P2 Max2 (currently run_count=1, max_runs=2) reaches max_runs=2 -> auto-disables with completed!
    let manual_res = http_request(addr, "POST", &format!("/api/v1/tasks/{t_p2_max2}/schedule/trigger"), None).await;
    assert_eq!(manual_res.status, 200, "manual trigger failed: {}", manual_res.text());
    let manual_json: Value = manual_res.json();
    let manual_run_id = manual_json["run_id"].as_str().unwrap().to_string();
    assert_eq!(manual_json["schedule"]["run_count"], 2);
    assert_eq!(manual_json["schedule"]["enabled"], false);
    assert_eq!(manual_json["schedule"]["last_status"], "completed");
    assert_eq!(manual_json["schedule"]["last_run_id"], manual_run_id);
    wait_run_status(addr, &manual_run_id, Duration::from_secs(15), "waiting_approval").await;
    approve_all_pending(addr, &ws_id, 1, "Approve manual trigger leaf").await;
    wait_run_status(addr, &manual_run_id, Duration::from_secs(15), "completed").await;

    // Verify OrchestratorCommand::SweepDueSchedules works end-to-end through spawn_orchestrator
    let t_sweep = create_task_id(addr, &ws_id, mk_agent_task("Sweep Now Task", "P0", "src/sweep.rs")).await;
    let past_dt = Utc::now() - chrono::Duration::seconds(5);
    api_put(
        addr,
        &format!("/api/v1/tasks/{t_sweep}/schedule"),
        json!({
            "enabled": true,
            "kind": "once",
            "run_at": past_dt.to_rfc3339(),
            "dispatch_mode": "mock"
        }),
        200,
    )
    .await;
    srv.state
        .orchestrator_tx
        .send(OrchestratorCommand::SweepDueSchedules)
        .await
        .unwrap();

    let sweep_run_id = wait_until(Duration::from_secs(10), "SweepDueSchedules trigger", || async {
        let s = api_get(addr, &format!("/api/v1/tasks/{t_sweep}/schedule")).await;
        if s["schedule"]["run_count"] == 1 && s["schedule"]["last_status"] == "completed" {
            Ok(s["schedule"]["last_run_id"].as_str().unwrap().to_string())
        } else {
            Err(format!("schedule not yet triggered: {s}"))
        }
    })
    .await;
    wait_run_status(addr, &sweep_run_id, Duration::from_secs(15), "waiting_approval").await;
    approve_all_pending(addr, &ws_id, 1, "Approve sweep leaf").await;
    wait_run_status(addr, &sweep_run_id, Duration::from_secs(15), "completed").await;

    // Sanity check exported types compile & match
    assert_eq!(PriorityLevel::from_priority(100), PriorityLevel::P0);
    assert_eq!(ScheduleLastStatus::Completed, ScheduleLastStatus::Completed);
}

// =============================================================================
// (d) Live Exec Cross-Unit Priority Preemption (P0 Individual vs P3 SharedBatch)
// =============================================================================

#[tokio::test]
async fn e2e_live_exec_priority_preempts_shared_batch_under_concurrency_cap() {
    let tmp = TempDirGuard::new("lokiro-e2e-live-prio");
    let ws_dir = tmp.path.join("ws");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let srv = spawn_test_server_with_max_parallel(&tmp.path.join("lokiro.db"), 1).await;
    let addr = srv.addr;

    let (ls_addr, _ls_handle) = spawn_agy_mock("prio-live", |cid, _prompt, _body| {
        format!("Completed live conversation {cid}")
    })
    .await;
    *srv.state.antigravity_conversation_override.write().await = Some(
        AntigravityConversationAdapter::with_endpoint(
            format!("http://{ls_addr}"),
            "csrf-prio-live",
            None,
        )
        .with_poll_interval(Duration::from_millis(10)),
    );

    let ws_id = create_ws(addr, "live-prio-ws", &ws_dir, "shared_lock").await;

    // P3 parent with 2 explicit `shared_batch` Antigravity agent siblings
    let parent_low = create_task_id(
        addr,
        &ws_id,
        json!({
            "title": "Low Priority Batch Parent",
            "priority_level": "P3",
            "isolation_mode": "shared_lock"
        }),
    )
    .await;
    let sb1 = create_task_id(
        addr,
        &ws_id,
        json!({
            "title": "Low Shared Batch Sibling 1",
            "status": "ready",
            "priority_level": "P3",
            "created_by_type": "agent",
            "parent_task_id": &parent_low,
            "preferred_provider": "antigravity",
            "isolation_mode": "shared_lock",
            "approval_policy": "none",
            "write_scope": ["src/sb1.rs"],
            "metadata": { "shared_conversation_mode": "shared_batch" }
        }),
    )
    .await;
    let sb2 = create_task_id(
        addr,
        &ws_id,
        json!({
            "title": "Low Shared Batch Sibling 2",
            "status": "ready",
            "priority_level": "P3",
            "created_by_type": "agent",
            "parent_task_id": &parent_low,
            "preferred_provider": "antigravity",
            "isolation_mode": "shared_lock",
            "approval_policy": "none",
            "write_scope": ["src/sb2.rs"],
            "metadata": { "shared_conversation_mode": "shared_batch" }
        }),
    )
    .await;
    create_edge(addr, &ws_id, &parent_low, &sb1, "hard_dependency").await;
    create_edge(addr, &ws_id, &parent_low, &sb2, "hard_dependency").await;

    // P0 individual Antigravity agent task (must strictly preempt the P3 shared_batch under max_parallel_steps=1!)
    let p0_ind = create_task_id(
        addr,
        &ws_id,
        json!({
            "title": "Urgent P0 Live Task",
            "status": "ready",
            "priority_level": "P0",
            "created_by_type": "agent",
            "preferred_provider": "antigravity",
            "isolation_mode": "shared_lock",
            "approval_policy": "none",
            "write_scope": ["src/urgent.rs"]
        }),
    )
    .await;

    let start_res = api_post(
        addr,
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        json!({
            "entry_task_ids": [&sb1, &sb2, &p0_ind],
            "include_pinned_context": false,
            "dispatch_live_agents": true
        }),
        201,
    )
    .await;
    let run_id = jid(&start_res["run"]);

    wait_run_status(addr, &run_id, Duration::from_secs(20), "waiting_approval").await;

    let timeline = get_timeline(addr, &format!("/api/v1/runs/{run_id}/timeline?limit=500")).await;
    let dispatched: Vec<String> = timeline
        .iter()
        .filter(|e| e.event_type == "orchestrator.step_dispatched")
        .filter_map(|e| e.task_id.clone())
        .collect();
    assert_eq!(dispatched.len(), 3, "expected all 3 live tasks dispatched: {dispatched:?}");
    assert_eq!(
        dispatched[0], p0_ind,
        "P0 individual must be dispatched strictly BEFORE P3 shared_batch group under max_parallel_steps=1: {dispatched:?}"
    );
}
