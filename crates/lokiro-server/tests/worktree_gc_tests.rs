//! Integration tests for workspace worktree GC, REST inspect/prune endpoints,
//! terminal-run automatic cleanup, CLI `prune-worktrees` parsing, and graceful shutdown WAL checkpointing.

use std::process::Command;
use std::time::Duration;

use chrono::Utc;
use clap::Parser;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use lokiro_core::RunStatus;
use lokiro_runtime::{LeaseAcquireRequest, WorktreeManager, resolve_git_binary, short_id};
use lokiro_server::app::build_app;
use lokiro_server::cli::{Cli, Commands};
use lokiro_server::orchestrator::{
    reap_stale_worktrees_all_workspaces, shutdown_orchestrator_and_store, spawn_orchestrator,
};
use lokiro_server::state::AppState;
use lokiro_store::{PendingWorktreeMergeRecord, Store};

mod common;
use common::{
    TempDirGuard, TestEnv, api_get, api_post, create_task_id, create_ws, jid,
    resolve_git_base_branch, wait_run_status, wait_until,
};

fn git_run(repo: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new(resolve_git_binary())
        .args(args)
        .current_dir(repo)
        .output()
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
async fn api_inspect_and_prune_worktrees_protects_active_runs_and_checkpoints() {
    let env = TestEnv::git("lokiro-gc-api").await;
    let base_branch = resolve_git_base_branch(&env.repo_dir);
    let ws_id = create_ws(env.addr, "gc-api-ws", &env.repo_dir, "git_worktree").await;

    // 1. Create an active workflow run (`Running`) with a real worktree under `.lokiro/worktrees/`.
    let t_active = create_task_id(
        env.addr,
        &ws_id,
        json!({ "title": "Active task", "status": "ready", "isolation_mode": "git_worktree" }),
    )
    .await;
    let active_run_res = api_post(
        env.addr,
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        json!({ "entry_task_ids": [t_active], "dispatch_mock_agents": false }),
        201,
    )
    .await;
    let active_run_id = jid(&active_run_res["run"]);

    let mgr = WorktreeManager::new();
    let wt_active = mgr
        .create_worktree(&env.repo_dir, &active_run_id, &t_active, Some(&base_branch))
        .await
        .expect("create active worktree");

    // 2. Create a terminal run (`Cancelled`) with a preserved checkpoint worktree in `pending_worktree_merges`.
    let t_ckpt = create_task_id(
        env.addr,
        &ws_id,
        json!({ "title": "Checkpoint task", "status": "ready", "isolation_mode": "git_worktree" }),
    )
    .await;
    let ckpt_run_res = api_post(
        env.addr,
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        json!({ "entry_task_ids": [t_ckpt], "dispatch_mock_agents": false, "supersede_active_runs": false }),
        201,
    )
    .await;
    let ckpt_run_id = jid(&ckpt_run_res["run"]);

    let wt_ckpt = mgr
        .create_worktree(&env.repo_dir, &ckpt_run_id, &t_ckpt, Some(&base_branch))
        .await
        .expect("create checkpoint worktree");
    std::fs::write(wt_ckpt.worktree_path.join("wip.txt"), "preserved wip\n").unwrap();
    mgr.checkpoint_worktree_changes(&wt_ckpt.worktree_path, "checkpoint wip")
        .await
        .expect("checkpoint commit");
    env.srv
        .state
        .store
        .upsert_pending_worktree_merge(PendingWorktreeMergeRecord {
            run_id: ckpt_run_id.clone(),
            task_id: t_ckpt.clone(),
            repo_root: env.repo_dir.to_string_lossy().into_owned(),
            worktree_path: wt_ckpt.worktree_path.to_string_lossy().into_owned(),
            branch: wt_ckpt.branch.clone(),
            target_branch: base_branch.clone(),
            created_at: Utc::now(),
        })
        .await
        .expect("upsert pending checkpoint");

    // Now cancel `ckpt_run_id` after the checkpoint is persisted; terminal-run cleanup must preserve it.
    env.srv
        .state
        .store
        .update_run_status(&ckpt_run_id, RunStatus::Cancelled, "human_director")
        .await
        .expect("cancel ckpt run");

    // Verify Store workspace-level query returns the pending checkpoint.
    let ws_pending = env
        .srv
        .state
        .store
        .list_pending_worktree_merges_for_workspace(&ws_id)
        .await
        .expect("list workspace pending merges");
    assert_eq!(ws_pending.len(), 1);
    assert_eq!(ws_pending[0].branch, wt_ckpt.branch);

    // 3. Create stale artifacts: a stale registered worktree, an orphan `lokiro/*` branch, and an empty run dir.
    let wt_stale = mgr
        .create_worktree(&env.repo_dir, "stale111-run", "stale222-task", Some(&base_branch))
        .await
        .expect("create stale worktree");
    git_run(&env.repo_dir, &["branch", "lokiro/stale999/task8888", "HEAD"]);
    let empty_run_dir = env.repo_dir.join(".lokiro").join("worktrees").join("empty777");
    std::fs::create_dir_all(&empty_run_dir).unwrap();

    // GET /api/v1/workspaces/{id}/worktrees should classify all items accurately.
    let inventory = api_get(env.addr, &format!("/api/v1/workspaces/{ws_id}/worktrees")).await;
    assert_eq!(inventory["workspace_id"], ws_id);
    assert_eq!(inventory["active_run_count"], 1, "inventory={inventory}");
    assert_eq!(inventory["pending_checkpoint_count"], 1, "inventory={inventory}");
    assert_eq!(inventory["stale_count"], 2, "inventory={inventory}");
    assert_eq!(inventory["empty_run_dirs"].as_array().unwrap().len(), 1);

    let items = inventory["worktrees"].as_array().unwrap();
    let active_item = items.iter().find(|i| i["branch"] == wt_active.branch).unwrap();
    assert_eq!(active_item["status"], "active_run");
    assert_eq!(active_item["run_id"], active_run_id);

    let ckpt_item = items.iter().find(|i| i["branch"] == wt_ckpt.branch).unwrap();
    assert_eq!(ckpt_item["status"], "pending_checkpoint");
    assert_eq!(ckpt_item["run_id"], ckpt_run_id);
    assert_eq!(ckpt_item["task_id"], t_ckpt);

    let stale_item = items.iter().find(|i| i["branch"] == wt_stale.branch).unwrap();
    assert_eq!(stale_item["status"], "stale");

    // POST /prune with dry_run=true must preview without deleting or writing audit events.
    let dry = api_post(
        env.addr,
        &format!("/api/v1/workspaces/{ws_id}/worktrees/prune"),
        json!({ "dry_run": true, "include_checkpoints": false }),
        200,
    )
    .await;
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["git_pruned"], false);
    assert_eq!(dry["skipped_protected"].as_array().unwrap().len(), 2);
    assert_eq!(dry["removed_worktrees"].as_array().unwrap().len(), 1);
    assert_eq!(dry["removed_branches"].as_array().unwrap().len(), 2);
    assert_eq!(dry["removed_empty_run_dirs"].as_array().unwrap().len(), 2);
    assert!(wt_stale.worktree_path.exists());
    assert!(empty_run_dir.exists());

    // POST /prune with dry_run=false, include_checkpoints=false removes stale only and preserves active + checkpoint.
    let pruned = api_post(
        env.addr,
        &format!("/api/v1/workspaces/{ws_id}/worktrees/prune"),
        json!({ "dry_run": false, "include_checkpoints": false }),
        200,
    )
    .await;
    assert_eq!(pruned["dry_run"], false);
    assert_eq!(pruned["git_pruned"], true);
    assert!(pruned["errors"].as_array().unwrap().is_empty());
    assert_eq!(pruned["skipped_protected"].as_array().unwrap().len(), 2);
    assert!(!wt_stale.worktree_path.exists());
    assert!(!wt_stale.worktree_path.parent().unwrap().exists());
    assert!(!empty_run_dir.exists());
    assert!(wt_active.worktree_path.exists(), "active run worktree must be protected");
    assert!(wt_ckpt.worktree_path.exists(), "checkpoint worktree must be protected by default");

    // Audit trail must record `worktree.pruned`.
    let audit_events = api_get(
        env.addr,
        &format!("/api/v1/workspaces/{ws_id}/audit?event_type=worktree.pruned"),
    )
    .await;
    let pruned_events = audit_events.as_array().unwrap();
    assert!(!pruned_events.is_empty(), "expected worktree.pruned audit event");

    // POST /prune with include_checkpoints=true removes terminal checkpoint too, while STILL protecting active run.
    let pruned_ckpt = api_post(
        env.addr,
        &format!("/api/v1/workspaces/{ws_id}/worktrees/prune"),
        json!({ "dry_run": false, "include_checkpoints": true }),
        200,
    )
    .await;
    assert_eq!(pruned_ckpt["skipped_protected"].as_array().unwrap().len(), 1);
    assert_eq!(pruned_ckpt["skipped_protected"][0]["branch"], wt_active.branch);
    assert!(!wt_ckpt.worktree_path.exists(), "checkpoint should be pruned when include_checkpoints=true");
    assert!(wt_active.worktree_path.exists(), "active run must remain protected even when include_checkpoints=true");

    let remaining_pending = env
        .srv
        .state
        .store
        .list_pending_worktree_merges_for_workspace(&ws_id)
        .await
        .unwrap();
    assert!(remaining_pending.is_empty(), "pruned checkpoint DB record should be removed");
}

#[tokio::test]
async fn terminal_run_auto_cleans_empty_run_dir_and_unprotected_residuals() {
    let env = TestEnv::git("lokiro-gc-term").await;
    let base_branch = resolve_git_base_branch(&env.repo_dir);
    let ws_id = create_ws(env.addr, "gc-term-ws", &env.repo_dir, "git_worktree").await;

    let t_id = create_task_id(
        env.addr,
        &ws_id,
        json!({ "title": "Cancelable task", "status": "ready", "isolation_mode": "git_worktree" }),
    )
    .await;
    let start_res = api_post(
        env.addr,
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        json!({ "entry_task_ids": [t_id], "dispatch_mock_agents": false }),
        201,
    )
    .await;
    let run_id = jid(&start_res["run"]);
    let run_short = short_id(&run_id);

    // Simulate an unprotected residual worktree under this run + an unrelated stale empty run dir.
    let mgr = WorktreeManager::new();
    let wt_residual = mgr
        .create_worktree(&env.repo_dir, &run_id, &t_id, Some(&base_branch))
        .await
        .expect("create residual wt");
    let run_dir = env.repo_dir.join(".lokiro").join("worktrees").join(&run_short);
    assert!(run_dir.is_dir());

    let unrelated_empty = env.repo_dir.join(".lokiro").join("worktrees").join("other999");
    std::fs::create_dir_all(&unrelated_empty).unwrap();

    // Cancelling the run emits `run.cancelled` and triggers `cleanup_run_orchestrator_state` -> `cleanup_terminal_run_worktrees`.
    let _ = api_post(env.addr, &format!("/api/v1/runs/{run_id}/cancel"), json!({}), 200).await;
    let _ = wait_run_status(env.addr, &run_id, Duration::from_secs(10), "cancelled").await;

    wait_until(Duration::from_secs(15), "terminal run worktree & empty run dir cleanup", || {
        let wt_p = wt_residual.worktree_path.clone();
        let rd = run_dir.clone();
        async move {
            if !wt_p.exists() && !rd.exists() {
                Ok(())
            } else {
                Err(format!("wt_exists={} run_dir_exists={}", wt_p.exists(), rd.exists()))
            }
        }
    })
    .await;

    // Single-run cleanup must not have removed unrelated run directories yet.
    assert!(unrelated_empty.is_dir());

    // Periodic workspace reaper cleans remaining stale empty dirs across all workspaces.
    reap_stale_worktrees_all_workspaces(&env.srv.state).await;
    assert!(!unrelated_empty.exists(), "periodic reaper should remove stale empty run dir");
}

#[tokio::test]
async fn completed_mock_worktree_run_leaves_no_empty_run_directory() {
    let env = TestEnv::git("lokiro-gc-mock-complete").await;
    let ws_id = create_ws(env.addr, "gc-mock-ws", &env.repo_dir, "git_worktree").await;

    // Create a parent task with an already-present human leaf so Stage 1 doesn't need decomposition,
    // using `approval_policy: "none"` for automatic completion & merge.
    let t_leaf = create_task_id(
        env.addr,
        &ws_id,
        json!({
            "title": "Leaf worktree write",
            "status": "ready",
            "isolation_mode": "git_worktree",
            "approval_policy": "none",
            "write_scope": ["src/**"],
            "metadata": {
                "mock_write_file": { "relative_path": "src/clean.txt", "content": "merged cleanly\n" }
            }
        }),
    )
    .await;

    let start_res = api_post(
        env.addr,
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        json!({ "entry_task_ids": [t_leaf], "dispatch_mock_agents": true }),
        201,
    )
    .await;
    let run_id = jid(&start_res["run"]);
    let run_short = short_id(&run_id);

    // Approve any auto-decomposed agent leaf approvals if created, until run reaches `completed`.
    wait_until(Duration::from_secs(60), "mock worktree run completed", || {
        let addr = env.addr;
        let ws = ws_id.clone();
        let rid = run_id.clone();
        async move {
            let pending = api_get(addr, &format!("/api/v1/approvals?workspace_id={ws}&status=pending")).await;
            if let Some(arr) = pending.as_array() {
                for app in arr {
                    let aid = app["id"].as_str().unwrap();
                    let _ = api_post(
                        addr,
                        &format!("/api/v1/approvals/{aid}/resolve"),
                        json!({ "decision": "approved", "decided_by": "human_director" }),
                        200,
                    )
                    .await;
                }
            }
            let detail = api_get(addr, &format!("/api/v1/runs/{rid}")).await;
            if detail["run"]["status"] == "completed" {
                Ok(())
            } else {
                Err(format!("status={}", detail["run"]["status"]))
            }
        }
    })
    .await;

    let run_dir = env.repo_dir.join(".lokiro").join("worktrees").join(&run_short);
    wait_until(Duration::from_secs(10), "completed run_dir removed", || {
        let rd = run_dir.clone();
        async move {
            if !rd.exists() { Ok(()) } else { Err(format!("run_dir still exists: {}", rd.display())) }
        }
    })
    .await;

    let inventory = api_get(env.addr, &format!("/api/v1/workspaces/{ws_id}/worktrees")).await;
    assert_eq!(inventory["stale_count"], 0, "inventory={inventory}");
    assert!(inventory["empty_run_dirs"].as_array().unwrap().is_empty(), "inventory={inventory}");
}

#[tokio::test]
async fn graceful_shutdown_releases_leases_flushes_wal_and_cli_parses_prune_worktrees() {
    // Verify CLI subcommand parsing for `lokiro prune-worktrees`.
    let parsed = Cli::try_parse_from([
        "lokiro",
        "prune-worktrees",
        "--workspace",
        "D:/repo",
        "--db",
        ".lokiro/test.db",
        "--dry-run",
        "--include-checkpoints",
    ])
    .expect("parse prune-worktrees CLI");
    match parsed.command {
        Commands::PruneWorktrees { workspace, db, dry_run, include_checkpoints } => {
            assert_eq!(workspace, std::path::PathBuf::from("D:/repo"));
            assert_eq!(db, std::path::PathBuf::from(".lokiro/test.db"));
            assert!(dry_run);
            assert!(include_checkpoints);
        }
        other => panic!("unexpected command: {other:?}"),
    }

    // Verify Axum `.with_graceful_shutdown(...)` + `shutdown_orchestrator_and_store` + SQLite WAL TRUNCATE.
    let tmp = TempDirGuard::new("lokiro-graceful-shutdown");
    let db_path = tmp.path.join("lokiro.db");
    let store = Store::connect_path(&db_path).await.expect("connect sqlite");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().unwrap();
    let (state, cmd_rx) = AppState::with_port(store, addr.port());
    let orch_handle = spawn_orchestrator(state.clone(), cmd_rx);

    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let app = build_app(state.clone(), None, None);
    let srv_handle = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await
            .expect("graceful axum serve");
    });

    // Exercise HTTP write + acquire an in-memory lease.
    let ws_id = create_ws(addr, "shutdown-ws", &tmp.path, "shared_lock").await;
    let health: Value = api_get(addr, "/health").await;
    assert_eq!(health["status"], "ok");

    let lease = state
        .lease_mgr
        .acquire(
            LeaseAcquireRequest {
                workspace_id: ws_id.clone(),
                run_id: None,
                task_id: "t-lease".into(),
                agent_id: "agent-1".into(),
                glob_pattern: "src/**".into(),
                exclusive: true,
                ttl_seconds: Some(300),
            },
            Utc::now(),
        )
        .expect("acquire lease");
    assert_eq!(state.lease_mgr.active_leases(&ws_id, Utc::now()).unwrap().len(), 1);
    assert!(!lease.id.is_empty());

    // Trigger graceful shutdown, wait for HTTP server exit, then run orchestrator/store shutdown.
    shutdown_tx.send(()).expect("signal shutdown");
    tokio::time::timeout(Duration::from_secs(5), srv_handle)
        .await
        .expect("server shuts down promptly")
        .expect("server task ok");

    shutdown_orchestrator_and_store(&state, orch_handle).await;

    // All in-memory leases must be released.
    assert!(
        state.lease_mgr.active_leases(&ws_id, Utc::now()).unwrap().is_empty(),
        "graceful shutdown must release all in-memory leases"
    );

    // WAL file must be truncated cleanly (0 bytes or removed) after `shutdown_checkpoint()`.
    let wal_path = tmp.path.join("lokiro.db-wal");
    if wal_path.exists() {
        let wal_len = std::fs::metadata(&wal_path).unwrap().len();
        assert_eq!(wal_len, 0, "expected truncated WAL file after shutdown_checkpoint, got {wal_len} bytes");
    }

    // Re-open the database to verify full durability after shutdown.
    state.store.pool().close().await;
    let reopened = Store::connect_path(&db_path).await.expect("reopen db");
    let ws = reopened.get_workspace(&ws_id).await.expect("persisted workspace survives shutdown");
    assert_eq!(ws.name, "shutdown-ws");
    reopened.pool().close().await;
}
