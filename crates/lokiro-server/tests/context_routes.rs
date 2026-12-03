//! Integration tests for read-only context observability REST endpoints:
//! - `GET /api/v1/tasks/{task_id}/context-packet`
//! - `GET /api/v1/workspaces/{id}/context/arch-map`

use serde_json::json;

mod common;
use common::{TempDirGuard, api_get, api_post, api_req, create_task_id, create_ws_body, jid, spawn_test_server};

#[tokio::test]
async fn task_context_packet_preview_returns_layered_budget_breakdown_and_handles_404() {
    let tmp = TempDirGuard::new("lokiro-ctx-pkt-route");
    let repo_dir = tmp.path.join("repo");
    std::fs::create_dir_all(repo_dir.join("crates/core/src")).unwrap();
    std::fs::write(repo_dir.join("crates/core/src/lib.rs"), "//! Demo core crate.\npub fn ok() {}\n").unwrap();

    let db_path = tmp.path.join("lokiro.db");
    let srv = spawn_test_server(&db_path, None).await;
    let addr = srv.addr;

    let ws_id = create_ws_body(
        addr,
        json!({
            "name": "ctx-route-ws",
            "root_path": repo_dir.to_string_lossy(),
            "default_isolation": "git_worktree"
        }),
    )
    .await;

    let pinned_doc = api_post(
        addr,
        &format!("/api/v1/workspaces/{ws_id}/context/docs"),
        json!({
            "slug": "coding-rules",
            "title": "Coding Rules",
            "content": "Always keep SQLite WAL atomic and deterministic.",
            "pinned": true,
            "tags": ["rules"]
        }),
        201,
    )
    .await;
    let pinned_id = jid(&pinned_doc);

    let scoped_doc = api_post(
        addr,
        &format!("/api/v1/workspaces/{ws_id}/context/docs"),
        json!({
            "slug": "core-guide",
            "title": "Core Slicing Guide",
            "content": "Detailed slicing specification. ".repeat(120),
            "pinned": false,
            "tags": ["core"]
        }),
        201,
    )
    .await;
    let scoped_id = jid(&scoped_doc);

    let task_id = create_task_id(
        addr,
        &ws_id,
        json!({
            "title": "Optimize Context Budget",
            "description": "Verify context packet preview endpoint.",
            "status": "ready",
            "isolation_mode": "git_worktree",
            "write_scope": ["crates/core/**"],
            "context_doc_ids": [scoped_id]
        }),
    )
    .await;

    // 1. Default preview
    let preview = api_get(addr, &format!("/api/v1/tasks/{task_id}/context-packet")).await;
    assert_eq!(preview["default_token_budget"], lokiro_core::DEFAULT_CONTEXT_TOKEN_BUDGET);
    assert_eq!(preview["packet"]["task_id"], task_id);
    assert_eq!(preview["packet"]["pinned_docs"][0]["id"], pinned_id);
    assert_eq!(preview["packet"]["scoped_docs"][0]["id"], scoped_id);
    assert!(preview["stable_prefix"].as_str().unwrap().contains("Coding Rules"));
    assert!(preview["volatile_delta"].as_str().unwrap().contains("Optimize Context Budget"));
    assert!(preview["stable_prefix_tokens"].as_u64().unwrap() > 0);
    assert!(preview["volatile_delta_tokens"].as_u64().unwrap() > 0);
    assert!(preview["packet"]["prompt_cache_key"].as_str().unwrap().starts_with("lokiro:"));

    // 2. Custom tight token_budget enforces strict upper bound
    let tight = api_get(addr, &format!("/api/v1/tasks/{task_id}/context-packet?token_budget=160")).await;
    assert_eq!(tight["packet"]["token_budget"], 160);
    let total_tokens = tight["packet"]["total_estimated_tokens"].as_u64().unwrap();
    assert!(total_tokens <= 160, "expected total_estimated_tokens <= 160, got {total_tokens}");

    // 3. Unknown task returns 404
    let missing = api_req(addr, "GET", "/api/v1/tasks/nonexistent-task-id/context-packet", None, 404).await;
    assert_eq!(missing["code"], "NOT_FOUND");
}

#[tokio::test]
async fn workspace_arch_map_route_returns_cached_map_token_stats_and_override_detection() {
    let tmp = TempDirGuard::new("lokiro-arch-map-route");
    let repo_dir = tmp.path.join("repo");
    std::fs::create_dir_all(repo_dir.join("crates/alpha/src")).unwrap();
    std::fs::write(repo_dir.join("crates/alpha/src/lib.rs"), "//! Alpha domain module.\npub fn alpha() {}\n").unwrap();

    let db_path = tmp.path.join("lokiro.db");
    let srv = spawn_test_server(&db_path, None).await;
    let addr = srv.addr;

    let ws_id = create_ws_body(
        addr,
        json!({
            "name": "arch-route-ws",
            "root_path": repo_dir.to_string_lossy(),
            "default_isolation": "git_worktree"
        }),
    )
    .await;

    // 1. Without a pinned architecture doc, has_pinned_architecture_doc is false and arch_map is generated
    let resp1 = api_get(addr, &format!("/api/v1/workspaces/{ws_id}/context/arch-map")).await;
    assert_eq!(resp1["workspace_id"], ws_id);
    assert_eq!(resp1["has_pinned_architecture_doc"], false);
    assert_eq!(resp1["pinned_docs_tokens"], 0);
    assert_eq!(resp1["total_docs_tokens"], 0);
    assert_eq!(resp1["default_token_budget"], lokiro_core::DEFAULT_CONTEXT_TOKEN_BUDGET);
    let arch_map = resp1["arch_map"].as_str().unwrap();
    assert!(arch_map.contains("crates/alpha"), "expected crate alpha in arch_map:\n{arch_map}");
    assert!(resp1["arch_map_tokens"].as_u64().unwrap() > 0);

    // 2. Adding a pinned architecture doc flips has_pinned_architecture_doc to true and updates token totals
    let _ = api_post(
        addr,
        &format!("/api/v1/workspaces/{ws_id}/context/docs"),
        json!({
            "slug": "architecture-overview",
            "title": "Workspace Architecture",
            "content": "Custom pinned architecture charter covering all modules.",
            "pinned": true,
            "tags": ["architecture"]
        }),
        201,
    )
    .await;
    let _ = api_post(
        addr,
        &format!("/api/v1/workspaces/{ws_id}/context/docs"),
        json!({
            "slug": "scoped-notes",
            "title": "Scoped Notes",
            "content": "Unpinned module notes.",
            "pinned": false,
            "tags": ["notes"]
        }),
        201,
    )
    .await;

    let resp2 = api_get(addr, &format!("/api/v1/workspaces/{ws_id}/context/arch-map")).await;
    assert_eq!(resp2["has_pinned_architecture_doc"], true);
    let pinned_tok = resp2["pinned_docs_tokens"].as_u64().unwrap();
    let total_tok = resp2["total_docs_tokens"].as_u64().unwrap();
    assert!(pinned_tok > 0);
    assert!(total_tok > pinned_tok);

    // 3. Unknown workspace returns 404
    let missing = api_req(addr, "GET", "/api/v1/workspaces/nonexistent-ws-id/context/arch-map", None, 404).await;
    assert_eq!(missing["code"], "NOT_FOUND");
}
