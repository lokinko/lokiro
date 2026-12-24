use chrono::{Duration, Utc};
use serde_json::json;
use sqlx::Row;

use lokiro_core::{
    AgentProvider, ApprovalPolicy, DiscoveryPolicy, ExecutionMode, IsolationMode, LokiroError,
    RunMode, TaskAuthorType, TaskNode, TaskStatus, TodoItem, TodoPriority, TodoStatus, Workspace,
};
use lokiro_store::{Store, TodoListFilter, TodoUpdatePatch};

fn make_workspace(id: &str, root: &str) -> Workspace {
    let now = Utc::now();
    Workspace {
        id: id.to_string(),
        name: format!("Workspace {id}"),
        root_path: root.to_string(),
        description: Some("Todo store test workspace".to_string()),
        default_isolation: IsolationMode::GitWorktree,
        default_run_mode: RunMode::Default,
        default_execution_mode: ExecutionMode::SequentialSingleWindow,
        antigravity_project_id: None,
        created_at: now,
        updated_at: now,
    }
}

fn make_task(id: &str, ws_id: &str) -> TaskNode {
    let now = Utc::now();
    TaskNode {
        id: id.to_string(),
        workspace_id: ws_id.to_string(),
        title: format!("Task {id}"),
        description: String::new(),
        status: TaskStatus::Ready,
        priority: 10,
        isolation_mode: IsolationMode::GitWorktree,
        approval_policy: ApprovalPolicy::None,
        discovery_policy: DiscoveryPolicy::default(),
        write_scope: Vec::new(),
        read_scope: Vec::new(),
        context_doc_ids: Vec::new(),
        assigned_agent_id: None,
        preferred_provider: None,
        created_by_type: TaskAuthorType::Human,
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

fn make_todo(
    id: &str,
    workspace_id: Option<&str>,
    title: &str,
    status: TodoStatus,
    priority: TodoPriority,
    created_at: chrono::DateTime<Utc>,
) -> TodoItem {
    TodoItem {
        id: id.to_string(),
        workspace_id: workspace_id.map(ToString::to_string),
        title: title.to_string(),
        description: format!("Desc for {title}"),
        source: "manual".to_string(),
        status,
        priority,
        scheduled_at: None,
        cron_expr: None,
        preferred_provider: None,
        result_summary: None,
        result_payload: json!({}),
        last_error: None,
        linked_task_id: None,
        linked_run_id: None,
        metadata: json!({}),
        created_at,
        updated_at: created_at,
        executed_at: None,
        completed_at: None,
    }
}

#[tokio::test]
async fn migration_0013_creates_todo_items_table_and_indexes() {
    let store = Store::in_memory().await.unwrap();

    let tables: Vec<String> = sqlx::query(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'todo_items'",
    )
    .fetch_all(store.pool())
    .await
    .unwrap()
    .into_iter()
    .map(|r| r.get("name"))
    .collect();
    assert_eq!(tables, vec!["todo_items".to_string()]);

    let indexes: Vec<String> = sqlx::query(
        "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'todo_items' ORDER BY name",
    )
    .fetch_all(store.pool())
    .await
    .unwrap()
    .into_iter()
    .map(|r| r.get("name"))
    .collect();
    assert!(indexes.contains(&"idx_todo_items_workspace_status".to_string()));
    assert!(indexes.contains(&"idx_todo_items_status_priority".to_string()));
}

#[tokio::test]
async fn crud_filtering_rebind_unbind_and_fk_safe_audit_events() {
    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-a", "/tmp/todo-ws-a"))
        .await
        .unwrap();
    store
        .create_workspace(make_workspace("ws-b", "/tmp/todo-ws-b"))
        .await
        .unwrap();

    let t0 = Utc::now();

    // Empty title validation error.
    let err = store
        .create_todo(make_todo(
            "todo-empty",
            None,
            "   ",
            TodoStatus::Pending,
            TodoPriority::P2,
            t0,
        ))
        .await
        .unwrap_err();
    assert!(matches!(err, LokiroError::Validation(_)));

    // Nonexistent workspace_id returns NotFound.
    let err = store
        .create_todo(make_todo(
            "todo-missing-ws",
            Some("ws-does-not-exist"),
            "Bad ws",
            TodoStatus::Pending,
            TodoPriority::P2,
            t0,
        ))
        .await
        .unwrap_err();
    assert!(matches!(err, LokiroError::NotFound(_)));

    // Create unbound todo -> must NOT insert audit event (audit_events.workspace_id is NOT NULL FK).
    let unbound = store
        .create_todo(make_todo(
            "todo-unbound",
            None,
            "Inbox reminder",
            TodoStatus::Pending,
            TodoPriority::P2,
            t0,
        ))
        .await
        .unwrap();
    assert_eq!(unbound.workspace_id, None);
    let audit_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_events")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(audit_count, 0);

    // Updating an unbound todo succeeds without attempting an invalid audit FK write.
    let unbound = store
        .update_todo(
            &unbound.id,
            TodoUpdatePatch {
                title: Some("Inbox reminder updated".to_string()),
                priority: Some(TodoPriority::P1),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(unbound.title, "Inbox reminder updated");
    assert_eq!(unbound.priority, TodoPriority::P1);
    let audit_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_events")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(audit_count, 0);

    // Create bound todos across ws-a and ws-b with varying priorities and statuses.
    let todo_a_p0 = store
        .create_todo(make_todo(
            "todo-a-p0",
            Some("ws-a"),
            "Urgent ws-a fix",
            TodoStatus::Pending,
            TodoPriority::P0,
            t0 + Duration::seconds(2),
        ))
        .await
        .unwrap();
    let _todo_a_done = store
        .create_todo(make_todo(
            "todo-a-done",
            Some("ws-a"),
            "Done ws-a item",
            TodoStatus::Completed,
            TodoPriority::P3,
            t0 + Duration::seconds(1),
        ))
        .await
        .unwrap();
    let _todo_b_p2 = store
        .create_todo(make_todo(
            "todo-b-p2",
            Some("ws-b"),
            "Routine ws-b task",
            TodoStatus::Queued,
            TodoPriority::P2,
            t0 + Duration::seconds(3),
        ))
        .await
        .unwrap();

    // Priority ordering across all todos: P0 -> P1 -> P2 -> P3.
    let all = store.list_todos(TodoListFilter::default()).await.unwrap();
    let ids: Vec<&str> = all.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, vec!["todo-a-p0", "todo-unbound", "todo-b-p2", "todo-a-done"]);

    // Filter by workspace_id & status & limit.
    let ws_a_pending = store
        .list_workspace_todos("ws-a", Some(TodoStatus::Pending), None)
        .await
        .unwrap();
    assert_eq!(ws_a_pending.len(), 1);
    assert_eq!(ws_a_pending[0].id, todo_a_p0.id);

    let limited = store
        .list_todos(TodoListFilter {
            limit: Some(2),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(limited.len(), 2);

    // Filter unbound_only.
    let unbound_list = store
        .list_todos(TodoListFilter {
            unbound_only: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(unbound_list.len(), 1);
    assert_eq!(unbound_list[0].id, "todo-unbound");

    // Reject contradictory filter: workspace_id + unbound_only=true.
    let bad_filter = store
        .list_todos(TodoListFilter {
            workspace_id: Some("ws-a".to_string()),
            unbound_only: true,
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(matches!(bad_filter, LokiroError::Validation(_)));

    // Bind unbound -> ws-a, then rebind ws-a -> ws-b, then unbind via update_todo(Some(None)).
    let bound = store
        .bind_todo_workspace("todo-unbound", Some("ws-a"))
        .await
        .unwrap();
    assert_eq!(bound.workspace_id.as_deref(), Some("ws-a"));

    let rebound = store
        .bind_todo_workspace("todo-unbound", Some("ws-b"))
        .await
        .unwrap();
    assert_eq!(rebound.workspace_id.as_deref(), Some("ws-b"));

    let updated_running = store
        .update_todo(
            "todo-unbound",
            TodoUpdatePatch {
                status: Some(TodoStatus::Running),
                preferred_provider: Some(Some(AgentProvider::Antigravity)),
                result_summary: Some(Some("In progress".to_string())),
                result_payload: Some(json!({ "step": 1 })),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(updated_running.status, TodoStatus::Running);
    assert!(updated_running.executed_at.is_some());
    assert_eq!(updated_running.preferred_provider, Some(AgentProvider::Antigravity));
    assert_eq!(updated_running.result_summary.as_deref(), Some("In progress"));
    assert_eq!(updated_running.result_payload, json!({ "step": 1 }));

    let unbound_again = store
        .update_todo(
            "todo-unbound",
            TodoUpdatePatch {
                workspace_id: Some(None),
                status: Some(TodoStatus::Completed),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(unbound_again.workspace_id, None);
    assert_eq!(unbound_again.status, TodoStatus::Completed);
    assert!(unbound_again.completed_at.is_some());

    // Delete bound todo emits todo.deleted on ws-a; delete unbound todo succeeds with no FK error.
    let deleted_bound = store.delete_todo("todo-a-p0").await.unwrap();
    assert_eq!(deleted_bound.id, "todo-a-p0");
    assert!(matches!(
        store.get_todo("todo-a-p0").await.unwrap_err(),
        LokiroError::NotFound(_)
    ));

    let deleted_unbound = store.delete_todo("todo-unbound").await.unwrap();
    assert_eq!(deleted_unbound.workspace_id, None);

    // Check recorded audit events on ws-a and ws-b.
    let ws_a_events = store
        .list_timeline("ws-a", None, None, None, None)
        .await
        .unwrap();
    let ws_a_types: Vec<&str> = ws_a_events.iter().map(|e| e.event_type.as_str()).collect();
    assert!(ws_a_types.contains(&"todo.created"));
    assert!(ws_a_types.contains(&"todo.workspace_bound"));
    assert!(ws_a_types.contains(&"todo.deleted"));

    let ws_b_events = store
        .list_timeline("ws-b", None, None, None, None)
        .await
        .unwrap();
    let ws_b_types: Vec<&str> = ws_b_events.iter().map(|e| e.event_type.as_str()).collect();
    assert!(ws_b_types.contains(&"todo.created"));
    assert!(ws_b_types.contains(&"todo.workspace_bound"));
    assert!(ws_b_types.contains(&"todo.updated"));
}

#[tokio::test]
async fn deleting_workspace_or_linked_task_sets_todo_foreign_keys_to_null() {
    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-del", "/tmp/todo-ws-del"))
        .await
        .unwrap();
    let task = store
        .create_task(make_task("task-link", "ws-del"))
        .await
        .unwrap();

    let mut todo = make_todo(
        "todo-linked",
        Some("ws-del"),
        "Linked todo",
        TodoStatus::Queued,
        TodoPriority::P1,
        Utc::now(),
    );
    todo.linked_task_id = Some(task.id.clone());
    store.create_todo(todo).await.unwrap();

    // Deleting the linked task sets linked_task_id -> NULL while preserving workspace_id.
    store.delete_task(&task.id).await.unwrap();
    let after_task_del = store.get_todo("todo-linked").await.unwrap();
    assert_eq!(after_task_del.linked_task_id, None);
    assert_eq!(after_task_del.workspace_id.as_deref(), Some("ws-del"));

    // Deleting the workspace triggers ON DELETE SET NULL on workspace_id (todo survives as unbound).
    store.delete_workspace("ws-del").await.unwrap();
    let after_ws_del = store.get_todo("todo-linked").await.unwrap();
    assert_eq!(after_ws_del.workspace_id, None);
    assert_eq!(after_ws_del.title, "Linked todo");

    let unbound = store
        .list_todos(TodoListFilter {
            unbound_only: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(unbound.len(), 1);
    assert_eq!(unbound[0].id, "todo-linked");
}

#[tokio::test]
async fn consolidate_duplicate_path_workspaces_migrates_todo_items() {
    let store = Store::in_memory().await.unwrap();
    let t1 = "2026-01-01T00:00:00Z";
    let t2 = "2026-01-02T00:00:00Z";

    // Simulate two legacy unnormalized workspaces pointing to the exact same Windows directory.
    sqlx::query(
        "INSERT INTO workspaces (id, name, root_path, description, default_isolation, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind("ws-primary")
    .bind("Primary Repo")
    .bind(r"D:\Workspace\TodoMerge\")
    .bind(Some("primary"))
    .bind("git_worktree")
    .bind(t1)
    .bind(t1)
    .execute(store.pool())
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO workspaces (id, name, root_path, description, default_isolation, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind("ws-dup")
    .bind("Duplicate Repo")
    .bind("d:/workspace/todomerge")
    .bind(Some("duplicate"))
    .bind("git_worktree")
    .bind(t2)
    .bind(t2)
    .execute(store.pool())
    .await
    .unwrap();

    let now = Utc::now();
    store
        .create_todo(make_todo(
            "todo-primary",
            Some("ws-primary"),
            "Primary todo",
            TodoStatus::Pending,
            TodoPriority::P1,
            now,
        ))
        .await
        .unwrap();
    store
        .create_todo(make_todo(
            "todo-dup",
            Some("ws-dup"),
            "Duplicate workspace todo",
            TodoStatus::Queued,
            TodoPriority::P0,
            now,
        ))
        .await
        .unwrap();

    let consolidated = store.consolidate_duplicate_path_workspaces().await.unwrap();
    assert_eq!(consolidated, 1);

    // Duplicate workspace was deleted, and its todo was reassigned to ws-primary (NOT NULLed!).
    let workspaces = store.list_workspaces().await.unwrap();
    assert_eq!(workspaces.len(), 1);
    assert_eq!(workspaces[0].id, "ws-primary");

    let migrated = store.get_todo("todo-dup").await.unwrap();
    assert_eq!(migrated.workspace_id.as_deref(), Some("ws-primary"));

    let ws_todos = store
        .list_workspace_todos("ws-primary", None, None)
        .await
        .unwrap();
    assert_eq!(ws_todos.len(), 2);
    assert_eq!(ws_todos[0].id, "todo-dup");
    assert_eq!(ws_todos[1].id, "todo-primary");
}

#[tokio::test]
async fn list_todos_supports_priority_and_escaped_text_search_filters() {
    let store = Store::in_memory().await.unwrap();
    store
        .create_workspace(make_workspace("ws-search", "/tmp/todo-search"))
        .await
        .unwrap();

    let now = Utc::now();
    let mut t1 = make_todo(
        "t-search-1",
        Some("ws-search"),
        "Audit 100%_WAL lock contention",
        TodoStatus::Pending,
        TodoPriority::P0,
        now,
    );
    t1.source = "ci_webhook".to_string();
    store.create_todo(t1).await.unwrap();

    let mut t2 = make_todo(
        "t-search-2",
        Some("ws-search"),
        "Check routine digest",
        TodoStatus::Pending,
        TodoPriority::P2,
        now + Duration::seconds(1),
    );
    t2.description = "Reviews weekly SQLite telemetry metrics".to_string();
    t2.source = "cron".to_string();
    store.create_todo(t2).await.unwrap();

    // Priority filter
    let p0_only = store
        .list_todos(TodoListFilter {
            priority: Some(TodoPriority::P0),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(p0_only.len(), 1);
    assert_eq!(p0_only[0].id, "t-search-1");

    // Case-insensitive search across description & escaped LIKE wildcards (`%` and `_`)
    let by_desc = store
        .list_todos(TodoListFilter {
            workspace_id: Some("ws-search".to_string()),
            q: Some("sqlite telemetry".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(by_desc.len(), 1);
    assert_eq!(by_desc[0].id, "t-search-2");

    let by_escaped = store
        .list_todos(TodoListFilter {
            q: Some("100%_wal".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(by_escaped.len(), 1);
    assert_eq!(by_escaped[0].id, "t-search-1");

    let by_source = store
        .list_todos(TodoListFilter {
            q: Some("CI_WEBHOOK".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(by_source.len(), 1);
    assert_eq!(by_source[0].id, "t-search-1");
}
